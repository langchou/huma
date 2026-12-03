import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import {
  buildGdriveRemoteUrl,
  parseGdriveRemoteUrl,
  parseGoogleOAuthClientJson,
} from "../gdrive.ts";
import { __resetDemoStateForTests, humaApi } from "../ipc.ts";
import {
  GOOGLE_DRIVE_FREE_STORAGE_BYTES,
  GOOGLE_DRIVE_SAFE_CAP_BYTES,
} from "../quota-helpers.ts";
import { mountGoogleDriveOauth } from "../tauri.ts";

describe("parseGoogleOAuthClientJson", () => {
  test("parses Google Cloud Desktop OAuth JSON ({ installed })", () => {
    const raw = JSON.stringify({
      installed: {
        client_id: "1234567890-abc.apps.googleusercontent.com",
        project_id: "huma-sync-demo",
        auth_uri: "https://accounts.google.com/o/oauth2/auth",
        token_uri: "https://oauth2.googleapis.com/token",
        client_secret: "GOCSPX-desktop-secret-value",
        redirect_uris: ["http://localhost"],
      },
    });
    expect(parseGoogleOAuthClientJson(raw)).toEqual({
      clientId: "1234567890-abc.apps.googleusercontent.com",
      clientSecret: "GOCSPX-desktop-secret-value",
    });
  });

  test("parses Google Cloud Web OAuth JSON ({ web })", () => {
    const raw = JSON.stringify({
      web: {
        client_id: "  987654-web.apps.googleusercontent.com  ",
        client_secret: "  GOCSPX-web-secret  ",
      },
    });
    expect(parseGoogleOAuthClientJson(raw)).toEqual({
      clientId: "987654-web.apps.googleusercontent.com",
      clientSecret: "GOCSPX-web-secret",
    });
  });

  test("parses flat JSON with optional or missing client_secret", () => {
    expect(
      parseGoogleOAuthClientJson(
        JSON.stringify({
          client_id: "flat-id.apps.googleusercontent.com",
          client_secret: "GOCSPX-flat",
        }),
      ),
    ).toEqual({
      clientId: "flat-id.apps.googleusercontent.com",
      clientSecret: "GOCSPX-flat",
    });

    expect(
      parseGoogleOAuthClientJson(
        JSON.stringify({
          client_id: "pkce-only.apps.googleusercontent.com",
          client_secret: "   ",
        }),
      ),
    ).toEqual({
      clientId: "pkce-only.apps.googleusercontent.com",
    });

    expect(
      parseGoogleOAuthClientJson(
        JSON.stringify({
          clientId: "camel-id.apps.googleusercontent.com",
        }),
      ),
    ).toEqual({
      clientId: "camel-id.apps.googleusercontent.com",
    });
  });

  test("returns null cleanly on empty, malformed, non-object, or control-char payloads", () => {
    expect(parseGoogleOAuthClientJson("")).toBeNull();
    expect(parseGoogleOAuthClientJson("   \n  ")).toBeNull();
    expect(parseGoogleOAuthClientJson("{not valid json")).toBeNull();
    expect(parseGoogleOAuthClientJson("[]")).toBeNull();
    expect(parseGoogleOAuthClientJson('"string"')).toBeNull();
    expect(parseGoogleOAuthClientJson("null")).toBeNull();
    expect(parseGoogleOAuthClientJson("{}")).toBeNull();
    expect(parseGoogleOAuthClientJson(JSON.stringify({ installed: { client_id: "" } }))).toBeNull();
    expect(
      parseGoogleOAuthClientJson(JSON.stringify({ installed: { client_id: 12345 } })),
    ).toBeNull();
    expect(
      parseGoogleOAuthClientJson(
        JSON.stringify({ installed: { client_id: "bad\nid.apps.googleusercontent.com" } }),
      ),
    ).toBeNull();
    expect(
      parseGoogleOAuthClientJson(
        JSON.stringify({
          installed: {
            client_id: "ok.apps.googleusercontent.com",
            client_secret: "bad\r\nsecret",
          },
        }),
      ),
    ).toBeNull();
  });
});

describe("buildGdriveRemoteUrl & parseGdriveRemoteUrl", () => {
  test("builds canonical My Drive URLs cleanly", () => {
    expect(buildGdriveRemoteUrl("HumaSync", false)).toBe("gdrive://HumaSync");
    expect(buildGdriveRemoteUrl("", false)).toBe("gdrive://HumaSync");
    expect(buildGdriveRemoteUrl("   ", false)).toBe("gdrive://HumaSync");
    expect(buildGdriveRemoteUrl("/Backups//Huma/", false)).toBe("gdrive://Backups/Huma");
    expect(buildGdriveRemoteUrl("gdrive://Team\\Huma/", false)).toBe("gdrive://Team/Huma");
    expect(buildGdriveRemoteUrl("folder/1AbCdEfGh", false)).toBe("gdrive://folder/1AbCdEfGh");
    expect(buildGdriveRemoteUrl("../escape/Huma", false)).toBe("gdrive://escape/Huma");
    expect(buildGdriveRemoteUrl("..", false)).toBe("gdrive://HumaSync");
  });

  test("builds canonical hidden appDataFolder URLs cleanly", () => {
    expect(buildGdriveRemoteUrl("", true)).toBe("gdrive://appDataFolder");
    expect(buildGdriveRemoteUrl("   ", true)).toBe("gdrive://appDataFolder");
    expect(buildGdriveRemoteUrl("appDataFolder", true)).toBe("gdrive://appDataFolder");
    expect(buildGdriveRemoteUrl("gdrive://appDataFolder", true)).toBe("gdrive://appDataFolder");
    expect(buildGdriveRemoteUrl("appDataFolder/HumaSync/", true)).toBe(
      "gdrive://appDataFolder/HumaSync",
    );
    expect(buildGdriveRemoteUrl("/vault/main/", true)).toBe("gdrive://appDataFolder/vault/main");
    expect(buildGdriveRemoteUrl("../..", true)).toBe("gdrive://appDataFolder");
  });

  test("round-trips existing gdrive:// URLs for edit mode", () => {
    expect(parseGdriveRemoteUrl("gdrive://appDataFolder")).toEqual({
      appData: true,
      folder: "",
    });
    expect(parseGdriveRemoteUrl("gdrive://appDataFolder/sub/path")).toEqual({
      appData: true,
      folder: "sub/path",
    });
    expect(parseGdriveRemoteUrl("gdrive://HumaSync")).toEqual({
      appData: false,
      folder: "HumaSync",
    });
    expect(parseGdriveRemoteUrl("gdrive://Backups/Huma")).toEqual({
      appData: false,
      folder: "Backups/Huma",
    });
  });
});

describe("Google Drive browser-preview IPC mocks", () => {
  beforeEach(() => {
    __resetDemoStateForTests();
  });

  afterEach(() => {
    __resetDemoStateForTests();
  });

  test("mountGoogleDriveOauth mounts gdrive remote with 15 GB free-tier quota & 14 GB safe cap", async () => {
    const mounted = await mountGoogleDriveOauth({
      remoteName: "gdrive-test",
      folder: "HumaVault",
      appData: false,
      clientId: "12345.apps.googleusercontent.com",
      applyFreeTierCap: true,
    });

    expect(mounted.authenticatedViaBrowser).toBe(true);
    expect(mounted.folder).toBe("HumaVault");
    expect(mounted.remote.kind).toBe("gdrive");
    expect(mounted.remote.providerHint).toBe("gdrive");
    expect(mounted.remote.url).toBe("gdrive://HumaVault");
    expect(mounted.remote.hasStoredCredentials).toBe(true);
    expect(mounted.remote.quota?.preset).toBe("gdrive-free");
    expect(mounted.remote.quota?.maxBytes).toBe(GOOGLE_DRIVE_SAFE_CAP_BYTES);

    const quota = await humaApi.getRemoteQuota("gdrive-test");
    expect(quota.supported).toBe(true);
    expect(quota.freeTier?.provider).toBe("google-drive");
    expect(quota.freeTier?.storageLimitBytes).toBe(GOOGLE_DRIVE_FREE_STORAGE_BYTES);
    expect(quota.freeTier?.safeRecommendedCapBytes).toBe(GOOGLE_DRIVE_SAFE_CAP_BYTES);
    expect(quota.freeTier?.classALimitMonthly).toBeUndefined();
    expect(quota.freeTier?.classBLimitMonthly).toBeUndefined();

    const rotated = await humaApi.rotateRemote({ remoteName: "gdrive-test", dryRun: true });
    expect(rotated.quotaAfter.freeTier?.provider).toBe("google-drive");
    expect(rotated.quotaAfter.freeTier?.usagePercent).toBe(
      Math.round((rotated.afterBytes / GOOGLE_DRIVE_FREE_STORAGE_BYTES) * 10000) / 100,
    );

    const appDataMounted = await humaApi.mountGoogleDriveOauth({
      remoteName: "gdrive-hidden",
      appData: true,
      applyFreeTierCap: true,
    });
    expect(appDataMounted.remote.url).toBe("gdrive://appDataFolder");
    expect(appDataMounted.folder).toBe("appDataFolder");

    const manual = await humaApi.upsertRemote({
      name: "gdrive-manual",
      mode: "add",
      provider: "gdrive",
      url: buildGdriveRemoteUrl("ManualSync", false),
      clientId: "manual-client.apps.googleusercontent.com",
      refreshToken: "1//demo-refresh-token",
    });
    expect(manual.kind).toBe("gdrive");
    expect(manual.hasStoredCredentials).toBe(true);

    // Restore original demo default remote for test isolation
    await humaApi.removeRemote("gdrive-test");
    await humaApi.removeRemote("gdrive-hidden");
    await humaApi.removeRemote("gdrive-manual");
    await humaApi.setDefaultRemote("origin");
  });
});
