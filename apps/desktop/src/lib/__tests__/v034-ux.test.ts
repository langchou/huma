import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { shortenHomePath, splitOverviewAgents } from "../agent-icons-data.ts";
import { parseGdriveRemoteUrl } from "../gdrive.ts";
import { __resetDemoStateForTests, formatIpcError, humaApi } from "../ipc.ts";
import { isGdriveRemote } from "../quota-helpers.ts";
import type { DetectedHarnessInfo, HarnessType } from "../types.ts";

beforeEach(() => {
  __resetDemoStateForTests();
});

afterEach(() => {
  __resetDemoStateForTests();
});

function makeAgent(harness: HarnessType, displayName: string = harness): DetectedHarnessInfo {
  return {
    harness,
    displayName,
    detected: true,
    enabled: true,
    dataDir: `~/.${harness}`,
  };
}

describe("splitOverviewAgents", () => {
  const fifteenAgents: DetectedHarnessInfo[] = [
    makeAgent("codex", "Codex"),
    makeAgent("opencode", "OpenCode"),
    makeAgent("cursor", "Cursor"),
    makeAgent("antigravity", "Antigravity"),
    makeAgent("pi", "Pi"),
    makeAgent("agy-cli", "Antigravity CLI"),
    makeAgent("claude-code", "Claude Code"),
    makeAgent("zcode", "ZCode"),
    makeAgent("workbuddy", "WorkBuddy"),
    makeAgent("hermes", "Hermes Agent"),
    makeAgent("claude-desktop", "Claude Desktop"),
    makeAgent("pi-desktop", "Pi Desktop"),
    makeAgent("workbuddy-ai", "WorkBuddy AI"),
    makeAgent("codebuddy", "CodeBuddy"),
    makeAgent("kimi", "Kimi Code"),
  ];

  test("sorts descending, keeps top 6 active agents visible, and collapses remaining active + 0-session agents", () => {
    const counts: Record<string, number> = {
      opencode: 240,
      antigravity: 105,
      pi: 103,
      "agy-cli": 87,
      "claude-code": 41,
      zcode: 11,
      codex: 10,
      workbuddy: 10,
      hermes: 4,
      "claude-desktop": 2,
      "pi-desktop": 0,
      "workbuddy-ai": 0,
      codebuddy: 0,
      cursor: 0,
      kimi: 0,
    };

    const { visibleAgents, collapsedAgents } = splitOverviewAgents(fifteenAgents, counts);

    expect(visibleAgents.map((a) => a.harness)).toEqual([
      "opencode",
      "antigravity",
      "pi",
      "agy-cli",
      "claude-code",
      "zcode",
    ]);
    expect(collapsedAgents.length).toBe(9);
    expect(collapsedAgents.slice(0, 4).map((a) => a.harness)).toEqual([
      "codex",
      "workbuddy",
      "hermes",
      "claude-desktop",
    ]);
    expect(collapsedAgents.slice(4).every((a) => (counts[a.harness] ?? 0) === 0)).toBe(true);
  });

  test("collapses 0-session agents even when fewer than maxVisible active agents exist", () => {
    const agents = [
      makeAgent("antigravity"),
      makeAgent("claude-code"),
      makeAgent("codex"),
      makeAgent("cursor"),
      makeAgent("kimi"),
    ];
    const { visibleAgents, collapsedAgents } = splitOverviewAgents(
      agents,
      { antigravity: 12, "claude-code": 4 },
      6,
    );

    expect(visibleAgents.map((a) => a.harness)).toEqual(["antigravity", "claude-code"]);
    expect(collapsedAgents.map((a) => a.harness)).toEqual(["codex", "cursor", "kimi"]);
  });

  test("shows up to 4 rows when all connected agents have 0 sessions", () => {
    const sixZeroAgents = fifteenAgents.slice(0, 6);
    const { visibleAgents, collapsedAgents } = splitOverviewAgents(sixZeroAgents, {}, 6);

    expect(visibleAgents.length).toBe(4);
    expect(collapsedAgents.length).toBe(2);
    expect(visibleAgents.map((a) => a.harness)).toEqual([
      "codex",
      "opencode",
      "cursor",
      "antigravity",
    ]);

    // Respects smaller explicit maxVisible when all have 0 sessions
    const capped = splitOverviewAgents(sixZeroAgents, {}, 2);
    expect(capped.visibleAgents.length).toBe(2);
    expect(capped.collapsedAgents.length).toBe(4);
  });

  test("handles empty input and small active lists with zero collapsed rows", () => {
    expect(splitOverviewAgents([], {})).toEqual({ visibleAgents: [], collapsedAgents: [] });

    const twoActive = [makeAgent("codex"), makeAgent("antigravity")];
    const res = splitOverviewAgents(twoActive, { antigravity: 9, codex: 3 });
    expect(res.visibleAgents.map((a) => a.harness)).toEqual(["antigravity", "codex"]);
    expect(res.collapsedAgents).toEqual([]);
  });
});

describe("formatIpcError deduplication", () => {
  test("never duplicates identical message and detail payloads", () => {
    const msg =
      "错误: 缺少 Google OAuth Client ID。请传入 --client-id <id>、--client-json <path>，或设置 HUMA_GDRIVE_CLIENT_ID 环境变量。";
    expect(
      formatIpcError({
        code: "CLI_FAILED",
        message: msg,
        detail: msg,
      }),
    ).toBe(msg);

    // ANSI and whitespace differences still deduplicate cleanly
    expect(
      formatIpcError({
        code: "CLI_FAILED",
        message: `\x1b[31m${msg}\x1b[0m`,
        detail: `  ${msg}  \n`,
      }),
    ).toBe(msg);
  });

  test("deduplicates when detail contains message or message contains detail", () => {
    expect(
      formatIpcError({
        code: "CLI_FAILED",
        message: "OAuth failed",
        detail: "OAuth failed: invalid_grant (token expired)",
      }),
    ).toBe("OAuth failed: invalid_grant (token expired)");

    expect(
      formatIpcError({
        code: "CLI_FAILED",
        message: "Remote upload failed: HTTP 403 Forbidden",
        detail: "HTTP 403 Forbidden",
      }),
    ).toBe("Remote upload failed: HTTP 403 Forbidden");
  });

  test("deduplicates already parenthesized identical strings and preserves distinct details", () => {
    expect(
      formatIpcError("错误: 缺少 Client ID (错误: 缺少 Client ID)"),
    ).toBe("错误: 缺少 Client ID");

    expect(
      formatIpcError({
        code: "CLI_FAILED",
        message: "Upload failed",
        detail: "ECONNRESET while connecting to Drive API",
      }),
    ).toBe("Upload failed (ECONNRESET while connecting to Drive API)");

    expect(
      formatIpcError({
        code: "CLI_FAILED",
        message: "",
        detail: "Only detail provided",
      }),
    ).toBe("Only detail provided");
  });
});

describe("v0.3.4 rclone Google Drive detection and resourceProfile config", () => {
  test("recognizes 1-click rclone://huma-gdrive remotes as Google Drive and round-trips edit URL parsing", () => {
    expect(
      isGdriveRemote({
        kind: "rclone",
        providerHint: "rclone",
        url: "rclone://huma-gdrive/HumaSync",
      }),
    ).toBe(true);
    expect(
      isGdriveRemote({
        kind: "rclone",
        providerHint: "rclone",
        url: "rclone://huma-gdrive:HumaSync",
      }),
    ).toBe(true);
    expect(
      isGdriveRemote({
        kind: "rclone",
        providerHint: "rclone",
        url: "rclone://custom-drive/Huma",
        quota: { preset: "gdrive-free" },
      }),
    ).toBe(true);
    expect(
      isGdriveRemote({
        kind: "rclone",
        providerHint: "rclone",
        url: "rclone://dropbox/Huma",
      }),
    ).toBe(false);

    // Regression for auditor-034 P1 #2: editing a 1-click rclone://huma-gdrive remote
    expect(parseGdriveRemoteUrl("rclone://huma-gdrive/HumaSync")).toEqual({
      appData: false,
      folder: "HumaSync",
    });
    expect(parseGdriveRemoteUrl("rclone://huma-gdrive:Backups/Huma")).toEqual({
      appData: false,
      folder: "Backups/Huma",
    });
    expect(parseGdriveRemoteUrl("rclone://huma-gdrive")).toEqual({
      appData: false,
      folder: "HumaSync",
    });
    expect(parseGdriveRemoteUrl("rclone://huma-gdrive/appDataFolder/vault")).toEqual({
      appData: true,
      folder: "vault",
    });
  });

  test("persists resourceProfile updates via updateConfig IPC", async () => {
    const initial = await humaApi.getConfig();
    expect(initial.resourceProfile).toBe("balanced");

    const eco = await humaApi.updateConfig({ resourceProfile: "eco" });
    expect(eco.resourceProfile).toBe("eco");

    const fast = await humaApi.updateConfig({ resourceProfile: "fast" });
    expect(fast.resourceProfile).toBe("fast");

    // Restore balanced default
    const restored = await humaApi.updateConfig({ resourceProfile: "balanced" });
    expect(restored.resourceProfile).toBe("balanced");
  });
});

describe("uninstall preview & execute IPC mocks", () => {
  test("previewUninstall respects removeCli and purgeData flags and produces tilde-shortenable paths", async () => {
    const defaultPlan = await humaApi.previewUninstall({
      removeCli: true,
      purgeData: false,
    });
    expect(defaultPlan.appBundlePath).toBe("/Applications/Huma.app");
    expect(defaultPlan.dataSizeBytes).toBeGreaterThan(0);
    expect(defaultPlan.items.some((i) => i.kind === "daemon")).toBe(true);
    expect(defaultPlan.items.some((i) => i.kind === "autostart")).toBe(true);
    expect(defaultPlan.items.some((i) => i.kind === "app")).toBe(true);
    expect(defaultPlan.items.some((i) => i.kind === "cache")).toBe(true);
    expect(defaultPlan.items.some((i) => i.kind === "cli")).toBe(true);
    expect(defaultPlan.items.some((i) => i.kind === "data")).toBe(false);

    for (const item of defaultPlan.items) {
      const shortened = shortenHomePath(item.path, defaultPlan.humaHome);
      expect(shortened.startsWith("/Users/")).toBe(false);
    }

    const keepCliPurgeData = await humaApi.previewUninstall({
      removeCli: false,
      purgeData: true,
    });
    expect(keepCliPurgeData.items.some((i) => i.kind === "cli")).toBe(false);
    const dataItem = keepCliPurgeData.items.find((i) => i.kind === "data");
    expect(dataItem).toBeDefined();
    expect(shortenHomePath(dataItem!.path, keepCliPurgeData.humaHome)).toBe("~/.huma");
  });

  test("executeUninstall stops daemon, honors flags, and returns immediate + exit-scheduled targets", async () => {
    const resKeepData = await humaApi.executeUninstall({
      removeCli: false,
      purgeData: false,
    });
    expect(resKeepData.started).toBe(true);
    expect(resKeepData.removedImmediately.length).toBeGreaterThan(0);
    expect(resKeepData.scheduledForExit.some((p) => p.endsWith("Huma.app"))).toBe(true);
    expect(resKeepData.scheduledForExit.some((p) => p.endsWith("/.huma"))).toBe(false);

    const resPurge = await humaApi.executeUninstall({
      removeCli: true,
      purgeData: true,
    });
    expect(resPurge.started).toBe(true);
    expect(resPurge.scheduledForExit.some((p) => p.endsWith("/.huma"))).toBe(true);

    // Restore demo daemon / autostart state for test isolation
    await humaApi.daemonStart();
    await humaApi.setAppAutostart(true);
  });

  test("rejects git-remote in upsertRemote while keeping local-folder supported", async () => {
    await expect(
      humaApi.upsertRemote({
        name: "bad-git",
        mode: "add",
        provider: "git-remote",
        url: "git@github.com:user/huma-sessions.git",
      }),
    ).rejects.toThrow();

    const local = await humaApi.upsertRemote({
      name: "tmp-local-folder",
      mode: "add",
      provider: "local-folder",
      url: "/tmp/huma-local-sync",
      initLocalBareRepo: true,
    });
    expect(local.providerHint).toBe("local-folder");
    await humaApi.removeRemote("tmp-local-folder");
  });

  test("Huma in-app brand marks use theme-adaptive tokens (no forced white square in Dark Mode)", () => {
    const appCss = readFileSync(resolve(import.meta.dir, "../../styles/app.css"), "utf-8");
    const popoverCss = readFileSync(resolve(import.meta.dir, "../../styles/popover.css"), "utf-8");

    const inlineMarkBlock = /\.huma-inline-mark\s*\{([^}]+)\}/.exec(appCss)?.[1] ?? "";
    expect(inlineMarkBlock).toContain("background: transparent;");
    expect(inlineMarkBlock).toContain("color: var(--fg);");
    expect(inlineMarkBlock).not.toContain("#ffffff");
    expect(inlineMarkBlock).not.toContain("#0a0a0a");

    const inlineMarkLgBlock = /\.huma-inline-mark-lg\s*\{([^}]+)\}/.exec(appCss)?.[1] ?? "";
    expect(inlineMarkLgBlock).toContain("background: var(--pill);");
    expect(inlineMarkLgBlock).not.toContain("#ffffff");

    const onboardingMarkBlock = /\.onboarding-mark\s*\{([^}]+)\}/.exec(appCss)?.[1] ?? "";
    expect(onboardingMarkBlock).toContain("background: var(--pill);");
    expect(onboardingMarkBlock).toContain("color: var(--fg);");
    expect(onboardingMarkBlock).not.toContain("#ffffff");
    expect(onboardingMarkBlock).not.toContain("#0a0a0a");

    const popoverMarkBlock =
      /\.pop-agent-btn\s+\.huma-inline-mark(?:,\s*\.brand-mark)?\s*\{([^}]+)\}/.exec(
        popoverCss,
      )?.[1] ?? "";
    expect(popoverMarkBlock).toContain("background: transparent;");
    expect(popoverMarkBlock).not.toContain("#ffffff");
    expect(popoverMarkBlock).not.toContain("#0a0a0a");
  });
});
