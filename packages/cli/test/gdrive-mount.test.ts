import { afterEach, describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createConnection } from "node:net";
import {
  getRemoteCredential,
  GOOGLE_DRIVE_FREE_STORAGE_BYTES,
  GOOGLE_DRIVE_SAFE_CAP_BYTES,
  HumaRepository,
  setRemoteCredential,
} from "@huma/core";
import {
  getRemoteEncryptionPassphrase,
  GOOGLE_DRIVE_FOLDER_MIME_TYPE,
  GOOGLE_DRIVE_SCOPE_APPDATA,
  GOOGLE_DRIVE_SCOPE_FILE,
} from "@huma/storage";
import { buildBrowserCommand } from "../src/browser.ts";
import { prepareGoogleDriveMount } from "../src/gdrive-mount.ts";

const CLI_ENTRY = resolve(import.meta.dir, "../src/index.ts");
const tempDirs: string[] = [];
const activeServers: Array<ReturnType<typeof Bun.serve>> = [];

// Prevent Bun's global 127.0.0.1 HTTP keep-alive pool from retaining closed loopback test sockets
const closeFetch = ((input: Parameters<typeof fetch>[0], init?: RequestInit) => {
  const headers = new Headers(init?.headers);
  headers.set("Connection", "close");
  return fetch(input, { ...init, headers });
}) as typeof fetch;

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (activeServers.length > 0) {
    try {
      activeServers.pop()!.stop(true);
    } catch {
      // ignore
    }
  }
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

interface MiniDriveItem {
  id: string;
  name: string;
  mimeType: string;
  parents: string[];
  space: "drive" | "appDataFolder";
  version: number;
  bytes: Uint8Array;
  modifiedTime: string;
}

function indexOfSubarray(haystack: Uint8Array, needle: Uint8Array, start = 0): number {
  outer: for (let i = start; i <= haystack.length - needle.length; i += 1) {
    for (let j = 0; j < needle.length; j += 1) {
      if (haystack[i + j] !== needle[j]) continue outer;
    }
    return i;
  }
  return -1;
}

function parseMultipart(body: Uint8Array, contentType: string): { metadata: Record<string, unknown>; media: Uint8Array } {
  const match = /boundary=([^\s;]+)/i.exec(contentType);
  if (!match) throw new Error("Missing boundary");
  const boundary = match[1]!.replace(/^"|"$/g, "");
  const enc = new TextEncoder();
  const delim = enc.encode(`--${boundary}`);
  const sep = enc.encode("\r\n\r\n");
  const p1 = indexOfSubarray(body, delim, 0);
  const p1End = indexOfSubarray(body, sep, p1 + delim.length);
  const p2 = indexOfSubarray(body, delim, p1End + sep.length);
  const metadata = JSON.parse(new TextDecoder().decode(body.subarray(p1End + sep.length, p2 - 2))) as Record<
    string,
    unknown
  >;
  const p2End = indexOfSubarray(body, sep, p2 + delim.length);
  const close = indexOfSubarray(body, enc.encode(`\r\n--${boundary}--`), p2End + sep.length);
  return { metadata, media: new Uint8Array(body.subarray(p2End + sep.length, close)) };
}

function startMiniDriveServer(options?: {
  expectedClientId?: string;
  expectedClientSecret?: string;
  accountEmail?: string;
}) {
  let idSeq = 1;
  let tokSeq = 1;
  let ts = Date.parse("2026-12-03T12:00:00.000Z");
  const nextIso = () => {
    ts += 1000;
    return new Date(ts).toISOString();
  };

  const validTokens = new Set<string>(["manual-access-token"]);
  const items = new Map<string, MiniDriveItem>();
  const expectedClientId = options?.expectedClientId ?? "cli-test-client.apps.googleusercontent.com";
  const expectedClientSecret = options?.expectedClientSecret ?? "cli-test-secret";
  const accountEmail = options?.accountEmail ?? "cli-user@example.com";
  let lastCodeVerifier = "";
  let exchangeCount = 0;

  const inferSpace = (parents: string[]): "drive" | "appDataFolder" => {
    for (const p of parents) {
      if (p === "appDataFolder") return "appDataFolder";
      if (items.get(p)?.space === "appDataFolder") return "appDataFolder";
    }
    return "drive";
  };

  const serialize = (item: MiniDriveItem) => ({
    id: item.id,
    name: item.name,
    mimeType: item.mimeType,
    version: String(item.version),
    md5Checksum: createHash("md5").update(item.bytes).digest("hex"),
    size: String(item.bytes.byteLength),
    modifiedTime: item.modifiedTime,
  });

  const withClose = (res: Response): Response => {
    const headers = new Headers(res.headers);
    headers.set("Connection", "close");
    return new Response(res.body, {
      status: res.status,
      statusText: res.statusText,
      headers,
    });
  };

  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req) {
      return withClose(await handleRequest(req));
    },
  });

  async function handleRequest(req: Request): Promise<Response> {
      const url = new URL(req.url);

      if (url.pathname === "/oauth/token" && req.method === "POST") {
        const form = new URLSearchParams(await req.text());
        if (form.get("client_id") !== expectedClientId) {
          return Response.json({ error: "invalid_client" }, { status: 401 });
        }
        if (expectedClientSecret && form.get("client_secret") !== expectedClientSecret) {
          return Response.json({ error: "invalid_client_secret" }, { status: 401 });
        }
        if (form.get("grant_type") === "authorization_code") {
          exchangeCount += 1;
          lastCodeVerifier = form.get("code_verifier") ?? "";
          const token = `oauth-access-${tokSeq++}`;
          validTokens.add(token);
          return Response.json({
            access_token: token,
            refresh_token: "oauth-refresh-token",
            expires_in: 3600,
            token_type: "Bearer",
          });
        }
        if (form.get("grant_type") === "refresh_token") {
          const token = `oauth-refreshed-${tokSeq++}`;
          validTokens.add(token);
          return Response.json({
            access_token: token,
            expires_in: 3600,
            token_type: "Bearer",
          });
        }
        return Response.json({ error: "unsupported_grant_type" }, { status: 400 });
      }

      const auth = req.headers.get("authorization") ?? "";
      const token = /^Bearer\s+(.+)$/i.exec(auth)?.[1]?.trim();
      if (!token || !validTokens.has(token)) {
        return Response.json({ error: { code: 401, message: "Unauthorized" } }, { status: 401 });
      }

      if (url.pathname === "/drive/v3/about" && req.method === "GET") {
        return Response.json({
          user: { emailAddress: accountEmail, displayName: "CLI User" },
          storageQuota: {
            limit: String(GOOGLE_DRIVE_FREE_STORAGE_BYTES),
            usage: "500000000",
            usageInDrive: "500000000",
          },
        });
      }

      if (url.pathname === "/drive/v3/files" && req.method === "GET") {
        const space = (url.searchParams.get("spaces") ?? "drive") as "drive" | "appDataFolder";
        const q = url.searchParams.get("q") ?? "";
        const nameMatch = /name\s*=\s*'((?:\\.|[^'\\])*)'/.exec(q);
        const parentMatch = /'((?:\\.|[^'\\])*)'\s+in\s+parents/.exec(q);
        const mimeEq = /mimeType\s*=\s*'([^']+)'/.exec(q)?.[1];
        const mimeNeq = /mimeType\s*!=\s*'([^']+)'/.exec(q)?.[1];
        const name = nameMatch ? nameMatch[1]!.replace(/\\(.)/g, "$1") : undefined;
        const parent = parentMatch ? parentMatch[1]!.replace(/\\(.)/g, "$1") : undefined;

        const list = Array.from(items.values())
          .filter((i) => i.space === space)
          .filter((i) => (name !== undefined ? i.name === name : true))
          .filter((i) => (parent !== undefined ? i.parents.includes(parent) : true))
          .filter((i) => (mimeEq !== undefined ? i.mimeType === mimeEq : true))
          .filter((i) => (mimeNeq !== undefined ? i.mimeType !== mimeNeq : true))
          .sort((a, b) => Date.parse(b.modifiedTime) - Date.parse(a.modifiedTime));

        return Response.json({ files: list.map(serialize) });
      }

      if (url.pathname === "/drive/v3/files" && req.method === "POST") {
        const meta = (await req.json()) as { name: string; mimeType?: string; parents?: string[] };
        const parents = meta.parents ?? ["root"];
        const item: MiniDriveItem = {
          id: `item-${idSeq++}`,
          name: meta.name,
          mimeType: meta.mimeType ?? GOOGLE_DRIVE_FOLDER_MIME_TYPE,
          parents,
          space: inferSpace(parents),
          version: 1,
          bytes: new Uint8Array(0),
          modifiedTime: nextIso(),
        };
        items.set(item.id, item);
        return Response.json(serialize(item));
      }

      const fileMatch = /^\/drive\/v3\/files\/([^/]+)$/.exec(url.pathname);
      if (fileMatch && req.method === "GET") {
        const item = items.get(decodeURIComponent(fileMatch[1]!));
        if (!item) return Response.json({ error: { code: 404, message: "Not Found" } }, { status: 404 });
        if (url.searchParams.get("alt") === "media") {
          return new Response(item.bytes, { status: 200 });
        }
        return Response.json(serialize(item));
      }

      if (fileMatch && req.method === "DELETE") {
        const id = decodeURIComponent(fileMatch[1]!);
        if (!items.has(id)) return Response.json({ error: { code: 404, message: "Not Found" } }, { status: 404 });
        items.delete(id);
        return new Response(null, { status: 204 });
      }

      if (url.pathname === "/upload/drive/v3/files" && req.method === "POST") {
        const { metadata, media } = parseMultipart(
          new Uint8Array(await req.arrayBuffer()),
          req.headers.get("content-type") ?? "",
        );
        const parents = Array.isArray(metadata.parents) ? (metadata.parents as string[]) : ["root"];
        const item: MiniDriveItem = {
          id: `item-${idSeq++}`,
          name: String(metadata.name),
          mimeType: "application/octet-stream",
          parents,
          space: inferSpace(parents),
          version: 1,
          bytes: media,
          modifiedTime: nextIso(),
        };
        items.set(item.id, item);
        return Response.json(serialize(item));
      }

      const patchMatch = /^\/upload\/drive\/v3\/files\/([^/]+)$/.exec(url.pathname);
      if (patchMatch && req.method === "PATCH") {
        const item = items.get(decodeURIComponent(patchMatch[1]!));
        if (!item) return Response.json({ error: { code: 404, message: "Not Found" } }, { status: 404 });
        item.bytes = new Uint8Array(await req.arrayBuffer());
        item.version += 1;
        item.modifiedTime = nextIso();
        return Response.json(serialize(item));
      }

      return Response.json({ error: { code: 404, message: "Unhandled" } }, { status: 404 });
    }

  activeServers.push(server);
  const origin = `http://127.0.0.1:${server.port}`;

  return {
    origin,
    apiBaseUrl: `${origin}/drive/v3`,
    uploadBaseUrl: `${origin}/upload/drive/v3`,
    tokenUrl: `${origin}/oauth/token`,
    getExchangeCount: () => exchangeCount,
    getLastCodeVerifier: () => lastCodeVerifier,
  };
}

async function runCli(
  args: string[],
  options: {
    humaHome: string;
    harnessHome: string;
    cwd: string;
    env?: Record<string, string | undefined>;
  },
) {
  const cleanEnv: Record<string, string | undefined> = { ...process.env };
  delete cleanEnv.HUMA_LANG;
  delete cleanEnv.LC_ALL;
  delete cleanEnv.LC_MESSAGES;
  delete cleanEnv.LANG;
  delete cleanEnv.HUMA_PASSPHRASE;
  delete cleanEnv.HUMA_ENCRYPTION_KEY;
  delete cleanEnv.HUMA_REMOTE_PASSPHRASE;
  delete cleanEnv.HUMA_GDRIVE_CLIENT_ID;
  delete cleanEnv.HUMA_GDRIVE_CLIENT_SECRET;
  delete cleanEnv.HUMA_GDRIVE_REFRESH_TOKEN;
  delete cleanEnv.HUMA_GDRIVE_ACCESS_TOKEN;

  const mergedEnv: Record<string, string> = {};
  for (const [k, v] of Object.entries({
    ...cleanEnv,
    HUMA_HOME: options.humaHome,
    HUMA_HARNESS_HOME: options.harnessHome,
    HUMA_NO_BROWSER: "1",
    NO_COLOR: "1",
    ...(options.env ?? {}),
  })) {
    if (v !== undefined) mergedEnv[k] = v;
  }

  const proc = Bun.spawn([process.execPath, "run", CLI_ENTRY, ...args], {
    cwd: options.cwd,
    env: mergedEnv,
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

describe("Google Drive CLI OAuth Mount & Commands", () => {
  test("prepareGoogleDriveMount performs loopback PKCE OAuth, enforces constant-time state, persists 0600 credentials, and reuses/relogins cleanly", async () => {
    const mock = startMiniDriveServer();
    const home = createTempDir("huma-cli-gdrive-oauth-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-oauth" });

    // Write Google Desktop Client JSON
    const clientJsonPath = join(home, "google-desktop-client.json");
    writeFileSync(
      clientJsonPath,
      JSON.stringify({
        installed: {
          client_id: "cli-test-client.apps.googleusercontent.com",
          client_secret: "cli-test-secret",
        },
      }),
    );

    // 1. State mismatch is rejected cleanly with HTTP 400
    let mismatchFetchPromise: Promise<Response> | null = null;
    await expect(
      prepareGoogleDriveMount({
        repo,
        remoteName: "origin",
        folder: "HumaSync",
        clientJsonPath,
        openBrowser: false,
        apiBaseUrl: mock.apiBaseUrl,
        uploadBaseUrl: mock.uploadBaseUrl,
        tokenUrl: mock.tokenUrl,
        fetchImpl: closeFetch,
        log: () => {},
        onAuthUrl: (authUrl) => {
          const parsed = new URL(authUrl);
          const redirectUri = parsed.searchParams.get("redirect_uri")!;
          mismatchFetchPromise = closeFetch(`${redirectUri}?code=test-code&state=tampered-state`);
        },
      }),
    ).rejects.toThrow(/state/i);
    expect(mismatchFetchPromise).not.toBeNull();
    const mismatchRes = await mismatchFetchPromise!;
    expect(mismatchRes.status).toBe(400);
    await mismatchRes.text();

    // 2. Valid PKCE S256 loopback callback succeeds, exchanges code, verifies, and persists 0600 credentials
    let capturedScope = "";
    let callbackFetchPromise: Promise<Response> | null = null;
    const mounted = await prepareGoogleDriveMount({
      repo,
      remoteName: "origin",
      folder: "HumaSync",
      clientJsonPath,
      openBrowser: false,
      apiBaseUrl: mock.apiBaseUrl,
      uploadBaseUrl: mock.uploadBaseUrl,
      tokenUrl: mock.tokenUrl,
      fetchImpl: closeFetch,
      log: () => {},
      onAuthUrl: (authUrl) => {
        const parsed = new URL(authUrl);
        capturedScope = parsed.searchParams.get("scope") ?? "";
        const redirectUri = parsed.searchParams.get("redirect_uri")!;
        const state = parsed.searchParams.get("state")!;
        const challenge = parsed.searchParams.get("code_challenge")!;
        expect(parsed.searchParams.get("code_challenge_method")).toBe("S256");
        expect(redirectUri).toMatch(/^http:\/\/127\.0\.0\.1:\d+\/oauth2\/callback$/);
        expect(challenge.length).toBe(43);

        callbackFetchPromise = closeFetch(
          `${redirectUri}?code=valid-auth-code&state=${encodeURIComponent(state)}`,
        );
      },
    });

    expect(callbackFetchPromise).not.toBeNull();
    const cbRes = await callbackFetchPromise!;
    expect(cbRes.status).toBe(200);
    expect(await cbRes.text()).toContain("Google Drive Connected");
    expect(capturedScope).toBe(GOOGLE_DRIVE_SCOPE_FILE);
    expect(mounted.authenticatedViaBrowser).toBe(true);
    expect(mounted.remoteUrl).toBe("gdrive://HumaSync");
    expect(mounted.accountEmail).toBe("cli-user@example.com");
    expect(mock.getExchangeCount()).toBe(1);
    expect(mock.getLastCodeVerifier()).toHaveLength(43);

    const saved = getRemoteCredential(repo.paths, "origin");
    expect(saved?.kind).toBe("gdrive");
    if (saved?.kind === "gdrive") {
      expect(saved.clientId).toBe("cli-test-client.apps.googleusercontent.com");
      expect(saved.clientSecret).toBe("cli-test-secret");
      expect(saved.refreshToken).toBe("oauth-refresh-token");
      expect(saved.accountEmail).toBe("cli-user@example.com");
    }
    expect(statSync(repo.paths.credentialsPath).mode & 0o777).toBe(0o600);

    // 3. Second call without --relogin reuses verified credentials without browser login
    const reused = await prepareGoogleDriveMount({
      repo,
      remoteName: "origin",
      folder: "HumaSync",
      openBrowser: false,
      apiBaseUrl: mock.apiBaseUrl,
      uploadBaseUrl: mock.uploadBaseUrl,
      tokenUrl: mock.tokenUrl,
      fetchImpl: closeFetch,
      log: () => {},
    });
    expect(reused.authenticatedViaBrowser).toBe(false);
    expect(mock.getExchangeCount()).toBe(1);

    // 4. --app-data with --relogin uses least-privilege drive.appdata scope
    let appDataScope = "";
    let appCbPromise: Promise<Response> | null = null;
    const appMounted = await prepareGoogleDriveMount({
      repo,
      remoteName: "origin",
      appData: true,
      relogin: true,
      openBrowser: false,
      apiBaseUrl: mock.apiBaseUrl,
      uploadBaseUrl: mock.uploadBaseUrl,
      tokenUrl: mock.tokenUrl,
      fetchImpl: closeFetch,
      log: () => {},
      onAuthUrl: (authUrl) => {
        const parsed = new URL(authUrl);
        appDataScope = parsed.searchParams.get("scope") ?? "";
        const redirectUri = parsed.searchParams.get("redirect_uri")!;
        const state = parsed.searchParams.get("state")!;
        appCbPromise = closeFetch(
          `${redirectUri}?code=appdata-code&state=${encodeURIComponent(state)}`,
        );
      },
    });
    expect(appCbPromise).not.toBeNull();
    const appCbRes = await appCbPromise!;
    expect(appCbRes.status).toBe(200);
    await appCbRes.text();
    expect(appDataScope).toBe(GOOGLE_DRIVE_SCOPE_APPDATA);
    expect(appMounted.remoteUrl).toBe("gdrive://appDataFolder");
    expect(appMounted.space).toBe("appDataFolder");
    expect(appMounted.authenticatedViaBrowser).toBe(true);
    expect(mock.getExchangeCount()).toBe(2);
  });

  test("CLI remote add/set-url/verify/quota/push/pull and mount-gdrive --no-browser --json work end-to-end in EN and ZH-CN", async () => {
    const mock = startMiniDriveServer();
    const home = createTempDir("huma-cli-gdrive-e2e-");
    const harnessHome = createTempDir("huma-cli-gdrive-harness-");
    const cwd = createTempDir("huma-cli-gdrive-cwd-");

    const clientJsonPath = join(cwd, "client_secret.json");
    writeFileSync(
      clientJsonPath,
      JSON.stringify({
        installed: {
          client_id: "cli-test-client.apps.googleusercontent.com",
          client_secret: "cli-test-secret",
        },
      }),
    );

    const baseEnv = {
      HUMA_GDRIVE_API_BASE_URL: mock.apiBaseUrl,
      HUMA_GDRIVE_UPLOAD_BASE_URL: mock.uploadBaseUrl,
      HUMA_GDRIVE_TOKEN_URL: mock.tokenUrl,
    };

    // Init repo & create a session
    expect((await runCli(["init", "--device-id", "mac-cli"], { humaHome: home, harnessHome, cwd, env: baseEnv })).exitCode).toBe(0);
    expect(
      (await runCli(["session", "new", "Drive CLI Session", "--global"], { humaHome: home, harnessHome, cwd, env: baseEnv })).exitCode,
    ).toBe(0);
    expect((await runCli(["commit", "--no-sync", "--all", "-m", "Initial"], { humaHome: home, harnessHome, cwd, env: baseEnv })).exitCode).toBe(0);

    // remote add gdrive://HumaSync with --client-json + manual token
    const added = await runCli(
      [
        "remote",
        "add",
        "origin",
        "gdrive://HumaSync",
        "--client-json",
        clientJsonPath,
        "--access-token",
        "manual-access-token",
        "--refresh-token",
        "oauth-refresh-token",
        "--json",
      ],
      { humaHome: home, harnessHome, cwd, env: baseEnv },
    );
    expect(added.exitCode).toBe(0);
    const addedJson = JSON.parse(added.stdout) as { kind: string; url: string; hasStoredCredentials: boolean };
    expect(addedJson.kind).toBe("gdrive");
    expect(addedJson.url).toBe("gdrive://HumaSync");
    expect(addedJson.hasStoredCredentials).toBe(true);

    // remote list shows [gdrive] badge
    const listed = await runCli(["remote", "list"], { humaHome: home, harnessHome, cwd, env: baseEnv });
    expect(listed.exitCode).toBe(0);
    expect(listed.stdout).toContain("[gdrive]");
    expect(listed.stdout).toContain("gdrive://HumaSync");

    // remote verify
    const verified = await runCli(["remote", "verify", "--json"], { humaHome: home, harnessHome, cwd, env: baseEnv });
    expect(verified.exitCode).toBe(0);
    const verifyJson = JSON.parse(verified.stdout) as { ok: boolean; kind: string; message: string };
    expect(verifyJson.ok).toBe(true);
    expect(verifyJson.kind).toBe("gdrive");
    expect(verifyJson.message).toContain("cli-user@example.com");

    // remote quota set --preset gdrive-free
    const qSet = await runCli(
      ["remote", "quota", "set", "origin", "--preset", "gdrive-free", "--json"],
      { humaHome: home, harnessHome, cwd, env: baseEnv },
    );
    expect(qSet.exitCode).toBe(0);
    const qSetJson = JSON.parse(qSet.stdout) as {
      policy: { preset: string };
      resolvedPolicy: { maxBytes: number };
    };
    expect(qSetJson.policy.preset).toBe("gdrive-free");
    expect(qSetJson.resolvedPolicy.maxBytes).toBe(GOOGLE_DRIVE_SAFE_CAP_BYTES);

    // push & inspect quota in both EN and ZH-CN
    const pushRes = await runCli(["push", "origin", "--json"], { humaHome: home, harnessHome, cwd, env: baseEnv });
    expect(pushRes.exitCode).toBe(0);

    const quotaEn = await runCli(["--lang", "en", "remote", "quota", "origin"], {
      humaHome: home,
      harnessHome,
      cwd,
      env: baseEnv,
    });
    expect(quotaEn.exitCode).toBe(0);
    expect(quotaEn.stdout).toContain("Google Drive:");
    expect(quotaEn.stdout).toContain("15.00 GB");
    expect(quotaEn.stdout).toContain("14.00 GB");
    expect(quotaEn.stdout).not.toContain("Class A");

    const quotaZh = await runCli(["--lang", "zh-CN", "remote", "quota", "origin"], {
      humaHome: home,
      harnessHome,
      cwd,
      env: baseEnv,
    });
    expect(quotaZh.exitCode).toBe(0);
    expect(quotaZh.stdout).toContain("Google Drive：");
    expect(quotaZh.stdout).toContain("15.00 GB");
    expect(quotaZh.stdout).not.toContain("Class A");

    // End-to-end `huma remote mount-gdrive --no-browser --json` with env-injected secret & passphrase (zero secrets in argv!)
    const mountHome = createTempDir("huma-cli-gdrive-mount-subproc-");
    const proc = Bun.spawn(
      [
        process.execPath,
        "run",
        CLI_ENTRY,
        "remote",
        "mount-gdrive",
        "HumaTeam/Sync",
        "--name",
        "origin",
        "--client-id",
        "cli-test-client.apps.googleusercontent.com",
        "--preset",
        "gdrive-free",
        "--no-browser",
        "--json",
      ],
      {
        cwd,
        env: {
          ...process.env,
          HUMA_HOME: mountHome,
          HUMA_HARNESS_HOME: harnessHome,
          HUMA_NO_BROWSER: "1",
          NO_COLOR: "1",
          HUMA_GDRIVE_CLIENT_SECRET: "cli-test-secret",
          HUMA_REMOTE_PASSPHRASE: "env-only-e2ee-passphrase",
          ...baseEnv,
        },
        stdout: "pipe",
        stderr: "pipe",
      },
    );

    // Read stderr stream until the Google OAuth URL is emitted, then simulate the browser callback!
    const reader = proc.stderr.getReader();
    const decoder = new TextDecoder();
    let stderrBuf = "";
    let callbackTriggered = false;

    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      stderrBuf += decoder.decode(value, { stream: true });
      if (!callbackTriggered) {
        const urlMatch = /https:\/\/accounts\.google\.com\/o\/oauth2\/v2\/auth\?[^\s]+/.exec(
          stderrBuf,
        );
        if (urlMatch) {
          callbackTriggered = true;
          const authUrl = new URL(urlMatch[0]);
          const redirectUri = authUrl.searchParams.get("redirect_uri")!;
          const state = authUrl.searchParams.get("state")!;
          const cbRes = await closeFetch(
            `${redirectUri}?code=subproc-code&state=${encodeURIComponent(state)}`,
          );
          expect(cbRes.status).toBe(200);
          await cbRes.text();
        }
      }
    }

    const [stdoutText, exitCode] = await Promise.all([
      new Response(proc.stdout).text(),
      proc.exited,
    ]);
    expect(callbackTriggered).toBe(true);
    expect(exitCode).toBe(0);

    const mountJson = JSON.parse(stdoutText) as {
      provider: string;
      folder: string;
      accountEmail?: string;
      authenticatedViaBrowser: boolean;
      message: string;
      remote: {
        name: string;
        url: string;
        kind: string;
        hasStoredCredentials: boolean;
        hasEncryptionPassphrase?: boolean;
        quota?: { preset?: string; maxBytes?: number };
      };
    };
    expect(mountJson.provider).toBe("gdrive");
    expect(mountJson.folder).toBe("HumaTeam/Sync");
    expect(mountJson.accountEmail).toBe("cli-user@example.com");
    expect(mountJson.authenticatedViaBrowser).toBe(true);
    expect(mountJson.remote.kind).toBe("gdrive");
    expect(mountJson.remote.url).toBe("gdrive://HumaTeam/Sync");
    expect(mountJson.remote.hasStoredCredentials).toBe(true);
    expect(mountJson.remote.hasEncryptionPassphrase).toBe(true);
    expect(mountJson.remote.quota?.preset).toBe("gdrive-free");
    expect(mountJson.remote.quota?.maxBytes).toBe(GOOGLE_DRIVE_SAFE_CAP_BYTES);

    // Security hygiene: secrets stored ONLY in 0600 credentials.json, NEVER in config.json!
    const mountedRepo = new HumaRepository({ humaHome: mountHome });
    const rawConfig = readFileSync(mountedRepo.paths.configPath, "utf-8");
    expect(rawConfig).not.toContain("cli-test-secret");
    expect(rawConfig).not.toContain("oauth-refresh-token");
    expect(rawConfig).not.toContain("env-only-e2ee-passphrase");

    expect(getRemoteEncryptionPassphrase(mountedRepo.paths, "origin")).toBe(
      "env-only-e2ee-passphrase",
    );
    const persistedCred = getRemoteCredential(mountedRepo.paths, "origin");
    expect(persistedCred?.kind).toBe("gdrive");
    if (persistedCred?.kind === "gdrive") {
      expect(persistedCred.clientSecret).toBe("cli-test-secret");
      expect(persistedCred.refreshToken).toBe("oauth-refresh-token");
      expect(persistedCred.accountEmail).toBe("cli-user@example.com");
    }
    expect(statSync(mountedRepo.paths.credentialsPath).mode & 0o777).toBe(0o600);
  });

  test("buildBrowserCommand avoids cmd.exe on Windows and validates http(s) URLs", () => {
    const oauthUrl =
      "https://accounts.google.com/o/oauth2/v2/auth?client_id=abc&redirect_uri=http%3A%2F%2F127.0.0.1%3A1234&state=xyz&scope=drive";
    expect(buildBrowserCommand(oauthUrl, "win32")).toEqual([
      "rundll32",
      "url.dll,FileProtocolHandler",
      oauthUrl,
    ]);
    expect(buildBrowserCommand(oauthUrl, "darwin")).toEqual(["open", oauthUrl]);
    expect(buildBrowserCommand(oauthUrl, "linux")).toEqual(["xdg-open", oauthUrl]);

    // Reject dangerous schemes and control characters
    expect(buildBrowserCommand("javascript:alert(1)", "win32")).toBeNull();
    expect(buildBrowserCommand("file:///etc/passwd", "win32")).toBeNull();
    expect(buildBrowserCommand("https://example.com/?a=1\ncalc.exe", "win32")).toBeNull();
    expect(buildBrowserCommand("", "win32")).toBeNull();
  });

  test("OAuth callback sends security headers, unrefs lingering keep-alive sockets, and does not inherit stale clientSecret/refreshToken when clientId changes", async () => {
    const home = createTempDir("huma-cli-gdrive-reclient-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-reclient" });

    // Seed an existing Google Drive credential under an old clientId with a secret and refresh token
    setRemoteCredential(repo.paths, "origin", {
      kind: "gdrive",
      clientId: "old-client.apps.googleusercontent.com",
      clientSecret: "OLD-LEAKY-SECRET",
      refreshToken: "old-client-refresh-token",
      accessToken: "old-client-access-token",
      encryptionPassphrase: "keep-e2ee-passphrase",
    });

    // Mock server for the NEW secretless PKCE client (omits refresh_token in response to test non-inheritance!)
    let receivedClientId = "";
    let receivedClientSecret: string | null = null;
    const server = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      async fetch(req) {
        const url = new URL(req.url);
        if (url.pathname === "/oauth/token" && req.method === "POST") {
          const form = new URLSearchParams(await req.text());
          receivedClientId = form.get("client_id") ?? "";
          receivedClientSecret = form.get("client_secret");
          if (receivedClientSecret) {
            return Response.json({ error: "invalid_client" }, { status: 401 });
          }
          return Response.json({
            access_token: "new-client-access-token",
            expires_in: 3600,
            token_type: "Bearer",
          });
        }
        if (url.pathname === "/drive/v3/about") {
          return Response.json({
            user: { emailAddress: "new-client@example.com", displayName: "New Client" },
          });
        }
        return Response.json({ files: [] });
      },
    });
    activeServers.push(server);
    const origin = `http://127.0.0.1:${server.port}`;

    const captured: {
      callbackHeaders: Headers | null;
      notFoundHeaders: Headers | null;
      spareSocket: ReturnType<typeof createConnection> | null;
    } = {
      callbackHeaders: null,
      notFoundHeaders: null,
      spareSocket: null,
    };

    try {
      const result = await prepareGoogleDriveMount({
        repo,
        remoteName: "origin",
        folder: "HumaSync",
        clientId: "new-pkce-client.apps.googleusercontent.com",
        openBrowser: false,
        apiBaseUrl: `${origin}/drive/v3`,
        uploadBaseUrl: `${origin}/upload/drive/v3`,
        tokenUrl: `${origin}/oauth/token`,
        fetchImpl: closeFetch,
        log: () => {},
        onAuthUrl: async (authUrlStr) => {
          const authUrl = new URL(authUrlStr);
          const redirectUri = new URL(authUrl.searchParams.get("redirect_uri")!);
          const state = authUrl.searchParams.get("state")!;

          // Open a spare keep-alive TCP socket to simulate browser preconnect
          const sock = createConnection({
            host: "127.0.0.1",
            port: Number(redirectUri.port),
          });
          captured.spareSocket = sock;
          await new Promise<void>((resolveConn) => sock.once("connect", resolveConn));

          const nfRes = await closeFetch(`http://127.0.0.1:${redirectUri.port}/other`);
          captured.notFoundHeaders = nfRes.headers;
          await nfRes.text();

          const cbRes = await closeFetch(
            `${redirectUri.toString()}?code=pkce-code-123&state=${encodeURIComponent(state)}`,
          );
          expect(cbRes.status).toBe(200);
          captured.callbackHeaders = cbRes.headers;
          await cbRes.text();
        },
      });

      expect(result.authenticatedViaBrowser).toBe(true);
      expect(receivedClientId).toBe("new-pkce-client.apps.googleusercontent.com");
      expect(receivedClientSecret).toBeNull();

      // Security headers on callback 200 and 404 responses
      for (const hdrs of [captured.callbackHeaders, captured.notFoundHeaders]) {
        expect(hdrs).not.toBeNull();
        expect(hdrs!.get("cache-control")).toBe("no-store");
        expect(hdrs!.get("referrer-policy")).toBe("no-referrer");
        expect(hdrs!.get("x-content-type-options")).toBe("nosniff");
        expect(hdrs!.get("content-security-policy")).toBe(
          "default-src 'none'; style-src 'unsafe-inline'",
        );
      }

      // Stored credentials must NOT retain old clientSecret or old refreshToken, while preserving E2EE passphrase
      const cred = getRemoteCredential(repo.paths, "origin");
      expect(cred?.kind).toBe("gdrive");
      if (cred?.kind === "gdrive") {
        expect(cred.clientId).toBe("new-pkce-client.apps.googleusercontent.com");
        expect(cred.clientSecret).toBeUndefined();
        expect(cred.refreshToken).toBeUndefined();
        expect(cred.accessToken).toBe("new-client-access-token");
        expect(cred.encryptionPassphrase).toBe("keep-e2ee-passphrase");
      }
    } finally {
      captured.spareSocket?.destroy();
    }
  });

  test("1-click zero-form Google Drive OAuth via rclone (fresh auth, reuse, --app-data, --relogin, CLI JSON, and missing-tool fallback)", async () => {
    const root = createTempDir("huma-rclone-gdrive-");
    const home = join(root, "huma-home");
    const harnessHome = join(root, "harness-home");
    const stateFile = join(root, "mock-rclone-state.json");
    const logFile = join(root, "mock-rclone-log.jsonl");
    const mockRcloneBin = join(root, "mock-rclone");

    mkdirSync(harnessHome, { recursive: true });
    writeFileSync(stateFile, JSON.stringify({ remotes: {} }), "utf-8");

    writeFileSync(
      mockRcloneBin,
      `#!/usr/bin/env bun
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
const STATE = ${JSON.stringify(stateFile)};
const LOG = ${JSON.stringify(logFile)};
const args = process.argv.slice(2);
appendFileSync(LOG, JSON.stringify({ args, cwd: process.cwd(), noColor: process.env.NO_COLOR }) + "\\n");
const load = () => JSON.parse(readFileSync(STATE, "utf-8"));
const save = (s) => writeFileSync(STATE, JSON.stringify(s), "utf-8");

if (args[0] === "listremotes") {
  const s = load();
  for (const name of Object.keys(s.remotes)) console.log(name + ":");
  process.exit(0);
}
if (args[0] === "config" && args[1] === "show") {
  const s = load();
  const r = s.remotes[args[2]];
  if (!r) process.exit(1);
  let out = "[" + args[2] + "]\\ntype = drive\\nscope = " + r.scope;
  if (r.rootFolderId) out += "\\nroot_folder_id = " + r.rootFolderId;
  console.log(out);
  process.exit(0);
}
if (args[0] === "config" && args[1] === "create") {
  const name = args[2];
  const type = args[3];
  const scopeIdx = args.indexOf("scope");
  const scope = scopeIdx >= 0 ? args[scopeIdx + 1] : "drive.file";
  const rootIdx = args.indexOf("root_folder_id");
  const rootFolderId = rootIdx >= 0 ? args[rootIdx + 1] : "";
  if (type !== "drive") process.exit(2);
  console.log("If your browser doesn't open automatically go to http://127.0.0.1:53682/auth");
  const s = load();
  s.remotes[name] = { scope, rootFolderId, authorized: true };
  save(s);
  process.exit(0);
}
if (args[0] === "about") {
  const remoteName = (args[1] || "").replace(/:$/, "");
  const s = load();
  if (!s.remotes[remoteName]?.authorized) {
    console.error("token expired");
    process.exit(1);
  }
  console.log(JSON.stringify({ total: 15000000000, used: 123456, free: 14999876544 }));
  process.exit(0);
}
process.exit(0);
`,
      "utf-8",
    );
    chmodSync(mockRcloneBin, 0o755);

    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-rclone-gdrive" });

    // 1. Fresh zero-form mount (ZERO clientId, ZERO secret!) -> opens rclone browser auth
    const first = await prepareGoogleDriveMount({
      repo,
      remoteName: "origin",
      folder: "HumaSync",
      rcloneBin: mockRcloneBin,
      quiet: true,
      log: () => {},
      env: { ...process.env, HUMA_GDRIVE_CLIENT_ID: "", HUMA_DEFAULT_GDRIVE_CLIENT_ID: "" },
    });
    expect(first.authMethod).toBe("rclone-oauth");
    expect(first.remoteUrl).toBe("rclone://huma-gdrive/HumaSync");
    expect(first.folder).toBe("HumaSync");
    expect(first.space).toBe("drive");
    expect(first.authenticatedViaBrowser).toBe(true);
    expect(first.credential).toBeUndefined();

    // 2. Second call reuses already-authorized huma-gdrive without calling `config create` again
    const reused = await prepareGoogleDriveMount({
      repo,
      remoteName: "origin",
      folder: "HumaSync",
      rcloneBin: mockRcloneBin,
      quiet: true,
      log: () => {},
      env: { ...process.env, HUMA_GDRIVE_CLIENT_ID: "", HUMA_DEFAULT_GDRIVE_CLIENT_ID: "" },
    });
    expect(reused.authMethod).toBe("rclone-oauth");
    expect(reused.authenticatedViaBrowser).toBe(false);

    // 3. --app-data switches scope to drive.appfolder WITH root_folder_id appDataFolder
    const appDataMount = await prepareGoogleDriveMount({
      repo,
      remoteName: "origin",
      appData: true,
      rcloneBin: mockRcloneBin,
      quiet: true,
      log: () => {},
      env: { ...process.env, HUMA_GDRIVE_CLIENT_ID: "", HUMA_DEFAULT_GDRIVE_CLIENT_ID: "" },
    });
    expect(appDataMount.authMethod).toBe("rclone-oauth");
    expect(appDataMount.remoteUrl).toBe("rclone://huma-gdrive");
    expect(appDataMount.space).toBe("appDataFolder");
    expect(appDataMount.authenticatedViaBrowser).toBe(true);

    // Verify exact rclone config create args included `root_folder_id appDataFolder`
    const logLinesAfterAppData = readFileSync(logFile, "utf-8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line) as { args: string[] });
    const appDataCreateCall = [...logLinesAfterAppData]
      .reverse()
      .find((entry) => entry.args[0] === "config" && entry.args[1] === "create");
    expect(appDataCreateCall?.args).toEqual([
      "config",
      "create",
      "huma-gdrive",
      "drive",
      "scope",
      "drive.appfolder",
      "root_folder_id",
      "appDataFolder",
    ]);

    // 3b. Second --app-data call reuses remote when BOTH scope & root_folder_id match
    const appDataReused = await prepareGoogleDriveMount({
      repo,
      remoteName: "origin",
      appData: true,
      rcloneBin: mockRcloneBin,
      quiet: true,
      log: () => {},
      env: { ...process.env, HUMA_GDRIVE_CLIENT_ID: "", HUMA_DEFAULT_GDRIVE_CLIENT_ID: "" },
    });
    expect(appDataReused.authenticatedViaBrowser).toBe(false);

    // 3c. Legacy remote with scope=drive.appfolder but MISSING root_folder_id triggers re-create
    const brokenState = JSON.parse(readFileSync(stateFile, "utf-8")) as {
      remotes: Record<string, { scope: string; rootFolderId?: string; authorized: boolean }>;
    };
    brokenState.remotes["huma-gdrive"] = {
      scope: "drive.appfolder",
      rootFolderId: "",
      authorized: true,
    };
    writeFileSync(stateFile, JSON.stringify(brokenState), "utf-8");

    const appDataRepaired = await prepareGoogleDriveMount({
      repo,
      remoteName: "origin",
      appData: true,
      rcloneBin: mockRcloneBin,
      quiet: true,
      log: () => {},
      env: { ...process.env, HUMA_GDRIVE_CLIENT_ID: "", HUMA_DEFAULT_GDRIVE_CLIENT_ID: "" },
    });
    expect(appDataRepaired.authenticatedViaBrowser).toBe(true);
    const repairedState = JSON.parse(readFileSync(stateFile, "utf-8")) as {
      remotes: Record<string, { scope: string; rootFolderId?: string }>;
    };
    expect(repairedState.remotes["huma-gdrive"]?.rootFolderId).toBe("appDataFolder");

    // 3d. Switching back from --app-data to standard drive.file clears root_folder_id mismatch
    const backToDrive = await prepareGoogleDriveMount({
      repo,
      remoteName: "origin",
      folder: "HumaSync",
      rcloneBin: mockRcloneBin,
      quiet: true,
      log: () => {},
      env: { ...process.env, HUMA_GDRIVE_CLIENT_ID: "", HUMA_DEFAULT_GDRIVE_CLIENT_ID: "" },
    });
    expect(backToDrive.authenticatedViaBrowser).toBe(true);
    const driveState = JSON.parse(readFileSync(stateFile, "utf-8")) as {
      remotes: Record<string, { scope: string; rootFolderId?: string }>;
    };
    expect(driveState.remotes["huma-gdrive"]?.scope).toBe("drive.file");
    expect(driveState.remotes["huma-gdrive"]?.rootFolderId).toBe("");

    // 4. --relogin forces fresh rclone config create even when already authorized
    const relogged = await prepareGoogleDriveMount({
      repo,
      remoteName: "origin",
      appData: true,
      relogin: true,
      rcloneBin: mockRcloneBin,
      quiet: true,
      log: () => {},
      env: { ...process.env, HUMA_GDRIVE_CLIENT_ID: "", HUMA_DEFAULT_GDRIVE_CLIENT_ID: "" },
    });
    expect(relogged.authenticatedViaBrowser).toBe(true);

    // 5. Missing BOTH clientId AND rclone throws ONE concise bilingual message guiding brew install rclone
    await expect(
      prepareGoogleDriveMount({
        repo,
        remoteName: "origin",
        rcloneBin: "",
        log: () => {},
        env: { PATH: "/nonexistent-only", HUMA_GDRIVE_CLIENT_ID: "", HUMA_DEFAULT_GDRIVE_CLIENT_ID: "" },
        searchOnlyEnvPath: true,
      }),
    ).rejects.toThrow(/brew install rclone/);

    // 6. End-to-end CLI `huma remote mount-gdrive --json` with ZERO flags -> pure JSON stdout + 14 GB cap!
    const cliHome = createTempDir("huma-cli-rclone-gdrive-");
    const proc = Bun.spawn(
      ["bun", "run", CLI_ENTRY, "--home", cliHome, "--harness-home", harnessHome, "remote", "mount-gdrive", "--json"],
      {
        cwd: root,
        stdout: "pipe",
        stderr: "pipe",
        env: {
          ...process.env,
          HUMA_RCLONE_BIN: mockRcloneBin,
          HUMA_GDRIVE_CLIENT_ID: "",
          HUMA_DEFAULT_GDRIVE_CLIENT_ID: "",
          HUMA_NO_UPDATE_CHECK: "1",
          NO_COLOR: "1",
        },
      },
    );
    const [stdout, stderr, exitCode] = await Promise.all([
      new Response(proc.stdout).text(),
      new Response(proc.stderr).text(),
      proc.exited,
    ]);
    expect(exitCode).toBe(0);
    // Pure JSON stdout (no rclone browser URL noise leaked onto stdout!)
    const cliJson = JSON.parse(stdout) as {
      provider: string;
      url: string;
      folder: string;
      authMethod: string;
      authenticatedViaBrowser: boolean;
      remote: { kind: string; url: string; quota?: { preset?: string; maxBytes?: number } };
    };
    expect(cliJson.provider).toBe("gdrive");
    expect(cliJson.authMethod).toBe("rclone-oauth");
    expect(cliJson.url).toBe("rclone://huma-gdrive/HumaSync");
    expect(cliJson.folder).toBe("HumaSync");
    expect(cliJson.remote.kind).toBe("rclone");
    expect(cliJson.remote.quota?.preset).toBe("gdrive-free");
    expect(cliJson.remote.quota?.maxBytes).toBe(GOOGLE_DRIVE_SAFE_CAP_BYTES);
    expect(stderr).not.toContain("SyntaxError");
  });
});
