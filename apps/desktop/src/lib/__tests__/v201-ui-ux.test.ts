import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { getDaemonIndicator } from "../../components/Sidebar.tsx";
import { getTranslations, TRANSLATIONS } from "../i18n.ts";
import { __resetDemoStateForTests, humaApi, subscribeEvent } from "../ipc.ts";
import { __resetQuotaCacheForTests } from "../quota-helpers.ts";
import type { DaemonState, DaemonStatusReport, UploadProgressReport } from "../types.ts";

function makeDaemonState(overrides: Partial<DaemonState> = {}): DaemonState {
  return {
    status: "running",
    pid: 48291,
    startedAt: "2026-12-04T00:00:00Z",
    stoppedAt: null,
    intervalMs: 15_000,
    remoteName: "origin",
    autoPush: true,
    totalTicks: 12,
    totalCommits: 4,
    totalSyncs: 3,
    lastTickAt: "2026-12-04T01:00:00Z",
    lastSync: null,
    lastError: null,
    phase: "idle",
    paused: false,
    idleSeconds: 45,
    pendingUpload: false,
    pendingUploadCommits: 0,
    lastActivityAt: "2026-12-04T01:00:00Z",
    lastUploadAt: "2026-12-04T00:55:00Z",
    trackedSessionsCount: 12,
    lastSyncNowNonce: null,
    uploadProgress: null,
    activeRemote: null,
    ...overrides,
  };
}

function makeDaemonReport(
  stateOverrides: Partial<DaemonState> = {},
  running = true,
): DaemonStatusReport {
  return {
    running,
    stalePidCleaned: false,
    pid: running ? 48291 : null,
    state: running ? makeDaemonState(stateOverrides) : null,
    logPath: "~/.huma/sync.log",
  };
}

describe("Sidebar getDaemonIndicator (Issue #4 & #5)", () => {
  const trZh = getTranslations("zh-CN");
  const trEn = getTranslations("en");

  test("formats concise live upload progress (42/180), progress percentage, and detailed tooltip", () => {
    const progress: UploadProgressReport = {
      remoteName: "origin",
      stage: "uploading",
      completedObjects: 42,
      totalObjects: 180,
      completedBytes: 14_200_000,
      totalBytes: 68_500_000,
      completedEvents: 12,
      totalEvents: 48,
      waveIndex: 2,
      totalWaves: 8,
      detail: null,
    };
    const report = makeDaemonReport({
      phase: "uploading",
      activeRemote: "origin",
      uploadProgress: progress,
    });

    const zh = getDaemonIndicator(report, trZh);
    expect(zh.tone).toBe("accent");
    expect(zh.icon).toBe("sync");
    expect(zh.spinning).toBe(true);
    expect(zh.text).toBe("上传中 42/180");
    expect(zh.tooltip).toBe("已上传 14.2 MB / 68.5 MB · 波次 2/8");
    expect(zh.progressPercent).toBe(21);

    const en = getDaemonIndicator(report, trEn);
    expect(en.text).toBe("Uploading 42/180");
    expect(en.tooltip).toBe("Uploaded 14.2 MB / 68.5 MB · Wave 2/8");
    expect(en.progressPercent).toBe(21);
  });

  test("falls back to concise uploading copy when object counts are not yet available", () => {
    const report = makeDaemonReport({
      phase: "uploading",
      activeRemote: "origin",
      uploadProgress: null,
    });

    const zh = getDaemonIndicator(report, trZh);
    expect(zh.text).toBe("正在上传…");
    expect(zh.text.length).toBeLessThanOrEqual(8);
    expect(zh.icon).toBe("sync");
    expect(zh.spinning).toBe(true);
    expect(zh.progressPercent).toBeNull();

    const en = getDaemonIndicator(report, trEn);
    expect(en.text).toBe("Uploading…");
    expect(en.progressPercent).toBeNull();
  });

  test("shows crisp sync error label and preserves full ANSI-stripped error root cause in tooltip", () => {
    const rawErr = "\x1b[31mS3 PutObject failed: HTTP 403 InvalidAccessKeyId\x1b[0m";
    const report = makeDaemonReport({
      phase: "error",
      lastError: rawErr,
    });

    const zh = getDaemonIndicator(report, trZh);
    expect(zh.tone).toBe("error");
    expect(zh.icon).toBe("alert");
    expect(zh.spinning).toBe(false);
    expect(zh.text).toBe("同步出错");
    expect(zh.tooltip).toContain("S3 PutObject failed: HTTP 403 InvalidAccessKeyId");
    expect(zh.tooltip).not.toContain("\x1b[");

    const en = getDaemonIndicator(report, trEn);
    expect(en.text).toBe("Sync error");
    expect(en.tooltip).toContain("S3 PutObject failed: HTTP 403 InvalidAccessKeyId");

    // Even when daemon returns to idle with lingering lastError, error state remains visible
    const idleWithErr = makeDaemonReport({
      phase: "idle",
      lastError: "Connection timed out after 30s",
    });
    const zhIdleErr = getDaemonIndicator(idleWithErr, trZh);
    expect(zhIdleErr.tone).toBe("error");
    expect(zhIdleErr.icon).toBe("alert");
    expect(zhIdleErr.tooltip).toContain("Connection timed out after 30s");
  });

  test("maps synced, watching, paused, pending, and stopped states to crisp hairline vector icons", () => {
    expect(getDaemonIndicator(makeDaemonReport({ phase: "idle" }), trZh)).toMatchObject({
      tone: "green",
      icon: "check",
      spinning: false,
      text: "已同步",
      progressPercent: null,
    });
    expect(getDaemonIndicator(makeDaemonReport({ phase: "watching" }), trZh)).toMatchObject({
      tone: "green",
      icon: "cloud",
      spinning: false,
      text: "监听中",
    });
    expect(
      getDaemonIndicator(makeDaemonReport({ phase: "paused", paused: true }), trZh),
    ).toMatchObject({
      tone: "amber",
      icon: "pause",
      spinning: false,
      text: "已暂停",
    });
    expect(
      getDaemonIndicator(
        makeDaemonReport({ phase: "idle", pendingUpload: true, pendingUploadCommits: 3 }),
        trZh,
      ),
    ).toMatchObject({
      tone: "amber",
      icon: "pending",
      spinning: false,
      text: "待上传 (3)",
    });
    expect(getDaemonIndicator(makeDaemonReport({}, false), trZh)).toMatchObject({
      tone: "muted",
      icon: "stopped",
      spinning: false,
      text: "同步已停止",
    });
  });
});

describe("i18n en <-> zh-CN structural key parity", () => {
  function collectSchema(node: unknown, prefix = ""): Record<string, string> {
    const out: Record<string, string> = {};
    if (node && typeof node === "object" && !Array.isArray(node)) {
      for (const [k, v] of Object.entries(node as Record<string, unknown>)) {
        const key = prefix ? `${prefix}.${k}` : k;
        if (v && typeof v === "object" && !Array.isArray(v)) {
          Object.assign(out, collectSchema(v, key));
        } else {
          out[key] = Array.isArray(v) ? `array(${v.length})` : typeof v;
        }
      }
    }
    return out;
  }

  test("TRANSLATIONS['zh-CN'] and TRANSLATIONS.en have identical keys and value types", () => {
    const zhSchema = collectSchema(TRANSLATIONS["zh-CN"]);
    const enSchema = collectSchema(TRANSLATIONS.en);
    expect(Object.keys(zhSchema).sort()).toEqual(Object.keys(enSchema).sort());
    expect(zhSchema).toEqual(enSchema);
  });
});

describe("responsive sync & live upload progress demo IPC contract", () => {
  beforeEach(() => {
    __resetDemoStateForTests();
    __resetQuotaCacheForTests();
  });

  afterEach(() => {
    __resetDemoStateForTests();
    __resetQuotaCacheForTests();
  });

  test("gitSync emits uploadProgress updates during sync and returns alreadyInProgress flag", async () => {
    const observedProgress: Array<UploadProgressReport | null | undefined> = [];
    const unlisten = await subscribeEvent("daemon:state-changed", (payload) => {
      observedProgress.push(payload.state?.uploadProgress);
    });
    try {
      const res = await humaApi.gitSync({ remoteName: "origin" });
      expect(res.pushed).toBe(true);
      expect(res.alreadyInProgress).toBe(false);
      expect(observedProgress.some((p) => p && p.remoteName === "origin" && p.totalObjects > 0)).toBe(
        true,
      );
      expect(observedProgress.at(-1)).toBeNull();
    } finally {
      unlisten();
    }
  });
});
