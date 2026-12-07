import { afterEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import {
  AgentsView,
  formatClearAutoMirrorToast,
  getAutoMirrorScopeCopy,
  resolveAutoMirrorMode,
  resolveAutoMirrorSupportsCrossAgent,
  resolveAutoMirrorSupportsNative,
  shouldShowMirrorBadge,
  shouldShowMirrorSubrow,
  shouldShowMirrorToggle,
} from "../../views/AgentsView.tsx";
import { getTranslations, TRANSLATIONS } from "../i18n.ts";
import { __resetDemoStateForTests, humaApi, subscribeEvent } from "../ipc.ts";
import type { AutoMirrorProgressEvent, DetectedHarnessInfo } from "../types.ts";

const SRC_ROOT = resolve(import.meta.dir, "../..");

afterEach(() => {
  __resetDemoStateForTests();
});

describe("Per-Agent Auto-Mirror Mode demo IPC round-trip", () => {
  test("defaults native-capable demo harnesses to same-harness and handoff-only to off", async () => {
    __resetDemoStateForTests();
    const { harnesses } = await humaApi.detectHarnesses();

    const agy = harnesses.find((h) => h.harness === "antigravity");
    const agyCli = harnesses.find((h) => h.harness === "agy-cli");
    const claude = harnesses.find((h) => h.harness === "claude-code");
    const codex = harnesses.find((h) => h.harness === "codex");
    const pi = harnesses.find((h) => h.harness === "pi");
    const opencode = harnesses.find((h) => h.harness === "opencode");
    const cursor = harnesses.find((h) => h.harness === "cursor");
    const claudeDesktop = harnesses.find((h) => h.harness === "claude-desktop");

    expect(agy).toBeDefined();
    expect(agyCli).toBeDefined();
    expect(claude).toBeDefined();
    expect(codex).toBeDefined();
    expect(pi).toBeDefined();
    expect(opencode).toBeDefined();
    expect(cursor).toBeDefined();
    expect(claudeDesktop).toBeDefined();

    // Native-capable harnesses default to same-harness cross-device sync
    for (const h of [agy!, agyCli!, claude!, codex!, pi!, opencode!, cursor!]) {
      expect(h.autoMirrorMode).toBe("same-harness");
      expect(h.autoMirror).toBe(true);
      expect(h.supportsNativeAutoMirror).toBe(true);
      expect(h.mirroredSessionsCount).toBe(0);
    }

    // Binary same-family harnesses do not support cross-agent mirroring
    expect(agy?.supportsCrossAgentMirror).toBe(false);
    expect(agy?.pendingAntigravityRestart).toBe(false);
    expect(agyCli?.supportsCrossAgentMirror).toBe(false);

    // Text-native harnesses support opt-in cross-agent mirroring
    expect(claude?.supportsCrossAgentMirror).toBe(true);
    expect(codex?.supportsCrossAgentMirror).toBe(true);
    expect(pi?.supportsCrossAgentMirror).toBe(true);
    expect(opencode?.supportsCrossAgentMirror).toBe(true);
    expect(cursor?.supportsCrossAgentMirror).toBe(true);

    // Handoff-only harnesses default to off and do not support native auto-mirror
    expect(claudeDesktop?.supportsNativeAutoMirror).toBe(false);
    expect(claudeDesktop?.supportsCrossAgentMirror).toBe(false);
    expect(claudeDesktop?.autoMirrorMode).toBe("off");
    expect(claudeDesktop?.autoMirror).toBe(false);
  });

  test("setHarnessAutoMirrorMode persists modes, clamps unsupported modes, and emits events", async () => {
    __resetDemoStateForTests();

    let harnessChangedEvents = 0;
    let autoMirrorUpdatedEvents = 0;
    const unsubHarness = await subscribeEvent("harnesses:changed", () => {
      harnessChangedEvents += 1;
    });
    const unsubUpdated = await subscribeEvent("auto-mirror:updated", () => {
      autoMirrorUpdatedEvents += 1;
    });

    // Opt-in cross-agent on Claude Code
    const cfgCross = await humaApi.setHarnessAutoMirrorMode("claude-code", "cross-agent");
    expect(cfgCross.harnesses["claude-code"]?.autoMirrorMode).toBe("cross-agent");
    expect(cfgCross.harnesses["claude-code"]?.autoMirror).toBe(true);
    expect(harnessChangedEvents).toBe(1);
    expect(autoMirrorUpdatedEvents).toBe(1);

    // Pause local sync ("off") on Claude Code
    const cfgOff = await humaApi.setHarnessAutoMirrorMode("claude-code", "off");
    expect(cfgOff.harnesses["claude-code"]?.autoMirrorMode).toBe("off");
    expect(cfgOff.harnesses["claude-code"]?.autoMirror).toBe(false);

    // Attempting cross-agent on Antigravity clamps cleanly to same-harness
    const cfgAgyClamped = await humaApi.setHarnessAutoMirrorMode("antigravity", "cross-agent");
    expect(cfgAgyClamped.harnesses.antigravity?.autoMirrorMode).toBe("same-harness");
    expect(cfgAgyClamped.harnesses.antigravity?.autoMirror).toBe(true);

    // Attempting same-harness on handoff-only Claude Desktop clamps cleanly to off
    const cfgHandoff = await humaApi.setHarnessAutoMirrorMode("claude-desktop", "same-harness");
    expect(cfgHandoff.harnesses["claude-desktop"]?.autoMirrorMode).toBe("off");
    expect(cfgHandoff.harnesses["claude-desktop"]?.autoMirror).toBe(false);

    // Legacy boolean compat wrapper remains consistent
    const cfgCompatOn = await humaApi.setHarnessAutoMirror("claude-code", true);
    expect(cfgCompatOn.harnesses["claude-code"]?.autoMirrorMode).toBe("cross-agent");
    expect(cfgCompatOn.harnesses["claude-code"]?.autoMirror).toBe(true);

    const cfgCompatOff = await humaApi.setHarnessAutoMirror("antigravity", false);
    expect(cfgCompatOff.harnesses.antigravity?.autoMirrorMode).toBe("off");
    expect(cfgCompatOff.harnesses.antigravity?.autoMirror).toBe(false);

    unsubHarness();
    unsubUpdated();
  });

  test("runAutoMirrorNow distinguishes same-harness vs cross-agent, emits progress, and flags Antigravity restart", async () => {
    __resetDemoStateForTests();

    const progressEvents: AutoMirrorProgressEvent[] = [];
    let sessionsUpdatedCount = 0;
    const unsubProgress = await subscribeEvent("auto-mirror:progress", (ev) => {
      progressEvents.push(ev);
    });
    const unsubSessions = await subscribeEvent("sessions:updated", () => {
      sessionsUpdatedCount += 1;
    });

    // Default same-harness run on Claude Code mirrors same-tool sessions without manual toggle
    const sameRun = await humaApi.runAutoMirrorNow("claude-code");
    expect(sameRun.mirroredCount).toBe(2);
    expect(sameRun.failedCount).toBe(0);
    expect(sameRun.byHarness["claude-code"]).toBe(2);
    expect(sameRun.pendingAntigravityRestart).toBe(false);
    expect(sessionsUpdatedCount).toBe(1);
    expect(progressEvents.some((p) => p.harness === "claude-code" && p.active === true)).toBe(true);
    expect(progressEvents.some((p) => p.harness === "claude-code" && p.active === false)).toBe(
      true,
    );

    // Repeating same-harness is idempotent
    const sameRepeat = await humaApi.runAutoMirrorNow("claude-code");
    expect(sameRepeat.mirroredCount).toBe(0);
    expect(sameRepeat.skippedCount).toBe(2);

    // Opting into cross-agent mirrors additional cross-agent sessions
    await humaApi.setHarnessAutoMirrorMode("claude-code", "cross-agent");
    const crossRun = await humaApi.runAutoMirrorNow("claude-code");
    expect(crossRun.mirroredCount).toBeGreaterThan(0);
    const afterCross = await humaApi.detectHarnesses();
    expect(
      afterCross.harnesses.find((h) => h.harness === "claude-code")?.mirroredSessionsCount,
    ).toBe(2 + crossRun.mirroredCount);

    // Default same-harness run on Antigravity flags pendingAntigravityRestart
    const agyRun = await humaApi.runAutoMirrorNow("antigravity");
    expect(agyRun.mirroredCount).toBeGreaterThan(0);
    expect(agyRun.pendingAntigravityRestart).toBe(true);
    const afterAgy = await humaApi.detectHarnesses();
    expect(afterAgy.harnesses.find((h) => h.harness === "antigravity")?.pendingAntigravityRestart).toBe(
      true,
    );

    // Paused ("off") harness mirrors nothing
    await humaApi.setHarnessAutoMirrorMode("codex", "off");
    const pausedRun = await humaApi.runAutoMirrorNow("codex");
    expect(pausedRun.mirroredCount).toBe(0);
    expect(pausedRun.byHarness).toEqual({});

    // Handoff-only harness skips safely
    const handoffRun = await humaApi.runAutoMirrorNow("claude-desktop");
    expect(handoffRun.mirroredCount).toBe(0);
    expect(handoffRun.byHarness).toEqual({});

    unsubProgress();
    unsubSessions();
  });

  test("clearHarnessAutoMirrors resets mirroredSessionsCount & pendingAntigravityRestart and is idempotent", async () => {
    __resetDemoStateForTests();

    const emptyClear = await humaApi.clearHarnessAutoMirrors("antigravity");
    expect(emptyClear).toEqual({
      harness: "antigravity",
      removedCount: 0,
      keptModifiedCount: 0,
      freedBytes: 0,
      antigravityRunning: false,
    });

    const agyRun = await humaApi.runAutoMirrorNow("antigravity");
    expect(agyRun.mirroredCount).toBeGreaterThan(0);

    // Pausing keeps copies on disk until explicitly cleaned
    await humaApi.setHarnessAutoMirrorMode("antigravity", "off");
    const afterPause = await humaApi.detectHarnesses();
    const agyPaused = afterPause.harnesses.find((h) => h.harness === "antigravity");
    expect(agyPaused?.autoMirrorMode).toBe("off");
    expect(agyPaused?.mirroredSessionsCount).toBe(agyRun.mirroredCount);

    const clearReport = await humaApi.clearHarnessAutoMirrors("antigravity");
    expect(clearReport.removedCount).toBe(agyRun.mirroredCount);
    expect(clearReport.freedBytes).toBeGreaterThan(0);

    const afterClear = await humaApi.detectHarnesses();
    const agyCleared = afterClear.harnesses.find((h) => h.harness === "antigravity");
    expect(agyCleared?.mirroredSessionsCount).toBe(0);
    expect(agyCleared?.pendingAntigravityRestart).toBe(false);

    const repeatClear = await humaApi.clearHarnessAutoMirrors("antigravity");
    expect(repeatClear.removedCount).toBe(0);
  });
});

describe("Auto-Mirror mode resolution & scope copy differentiation", () => {
  test("resolves mode across explicit, legacy boolean, clamped, and handoff-only shapes", () => {
    // Explicit modes
    expect(
      resolveAutoMirrorMode({
        harness: "claude-code",
        autoMirrorMode: "same-harness",
        supportsCrossAgentMirror: true,
        supportsNativeAutoMirror: true,
      }),
    ).toBe("same-harness");
    expect(
      resolveAutoMirrorMode({
        harness: "claude-code",
        autoMirrorMode: "cross-agent",
        supportsCrossAgentMirror: true,
        supportsNativeAutoMirror: true,
      }),
    ).toBe("cross-agent");
    expect(
      resolveAutoMirrorMode({
        harness: "claude-code",
        autoMirrorMode: "off",
        supportsCrossAgentMirror: true,
        supportsNativeAutoMirror: true,
      }),
    ).toBe("off");

    // Binary harness clamps cross-agent -> same-harness
    expect(
      resolveAutoMirrorMode({
        harness: "antigravity",
        autoMirrorMode: "cross-agent",
        supportsCrossAgentMirror: false,
        supportsNativeAutoMirror: true,
      }),
    ).toBe("same-harness");

    // Legacy boolean fallback
    expect(resolveAutoMirrorMode({ harness: "claude-code", autoMirror: true })).toBe("cross-agent");
    expect(resolveAutoMirrorMode({ harness: "claude-code", autoMirror: false })).toBe("off");
    expect(resolveAutoMirrorMode({ harness: "antigravity", autoMirror: true })).toBe("same-harness");
    expect(resolveAutoMirrorMode({ harness: "antigravity", autoMirror: false })).toBe("off");

    // Unconfigured native defaults to same-harness; handoff-only always off
    expect(resolveAutoMirrorMode({ harness: "codex" })).toBe("same-harness");
    expect(resolveAutoMirrorMode({ harness: "antigravity" })).toBe("same-harness");
    expect(resolveAutoMirrorMode({ harness: "claude-desktop" })).toBe("off");
    expect(resolveAutoMirrorMode({ harness: "cline", autoMirrorMode: "same-harness" })).toBe("off");
    expect(resolveAutoMirrorMode({ harness: "t3code" })).toBe("off");
    expect(resolveAutoMirrorMode({ harness: "t3code", autoMirrorMode: "same-harness" })).toBe("off");
    expect(resolveAutoMirrorSupportsNative({ harness: "claude-desktop" })).toBe(false);
    expect(resolveAutoMirrorSupportsNative({ harness: "t3code" })).toBe(false);
    expect(resolveAutoMirrorSupportsCrossAgent({ harness: "t3code" })).toBe(false);
    expect(shouldShowMirrorToggle({ harness: "t3code" })).toBe(false);
    expect(resolveAutoMirrorSupportsNative({ harness: "antigravity" })).toBe(true);
    expect(resolveAutoMirrorSupportsCrossAgent({ harness: "antigravity" })).toBe(false);
    expect(resolveAutoMirrorSupportsCrossAgent({ harness: "claude-code" })).toBe(true);
  });

  test("differentiates scope copy for same-harness, cross-agent, Antigravity pending restart, and paused in zh-CN and en", () => {
    const zh = getTranslations("zh-CN");
    const en = getTranslations("en");

    expect(
      getAutoMirrorScopeCopy(
        { harness: "claude-code", autoMirrorMode: "same-harness", supportsCrossAgentMirror: true },
        zh,
      ),
    ).toBe("仅自动同步其他设备的同工具会话");
    expect(
      getAutoMirrorScopeCopy(
        { harness: "claude-code", autoMirrorMode: "same-harness", supportsCrossAgentMirror: true },
        en,
      ),
    ).toBe("Auto-syncs same-tool sessions from other devices");

    expect(
      getAutoMirrorScopeCopy(
        { harness: "claude-code", autoMirrorMode: "cross-agent", supportsCrossAgentMirror: true },
        zh,
      ),
    ).toBe("自动同步同工具 + 跨 Agent 镜像");
    expect(
      getAutoMirrorScopeCopy(
        { harness: "claude-code", autoMirrorMode: "cross-agent", supportsCrossAgentMirror: true },
        en,
      ),
    ).toBe("Auto-syncs same-tool + cross-agent sessions");

    expect(
      getAutoMirrorScopeCopy(
        {
          harness: "antigravity",
          autoMirrorMode: "same-harness",
          supportsCrossAgentMirror: false,
          supportsNativeAutoMirror: true,
          pendingAntigravityRestart: true,
        },
        zh,
      ),
    ).toBe("新会话已同步，重启 Antigravity 后生效");
    expect(
      getAutoMirrorScopeCopy(
        {
          harness: "antigravity",
          autoMirrorMode: "same-harness",
          supportsCrossAgentMirror: false,
          supportsNativeAutoMirror: true,
          pendingAntigravityRestart: true,
        },
        en,
      ),
    ).toBe("Restart Antigravity to view synced sessions");

    expect(
      getAutoMirrorScopeCopy(
        { harness: "claude-code", autoMirrorMode: "off", mirroredSessionsCount: 0 },
        zh,
      ),
    ).toBe("已暂停本地落盘 · 仅自动备份本机会话");
  });
});

describe("Auto-Mirror i18n en <-> zh-CN parity and AgentsView SSR", () => {
  test("keeps 100% key and value-type parity across agents.* and toasts.*", () => {
    const zh = TRANSLATIONS["zh-CN"];
    const en = TRANSLATIONS.en;

    const zhAgentKeys = Object.keys(zh.agents).sort();
    const enAgentKeys = Object.keys(en.agents).sort();
    expect(zhAgentKeys).toEqual(enAgentKeys);

    for (const key of zhAgentKeys) {
      const zhVal = zh.agents[key as keyof typeof zh.agents];
      const enVal = en.agents[key as keyof typeof en.agents];
      expect(typeof zhVal).toBe(typeof enVal);
    }

    const zhToastKeys = Object.keys(zh.toasts).sort();
    const enToastKeys = Object.keys(en.toasts).sort();
    expect(zhToastKeys).toEqual(enToastKeys);

    for (const key of zhToastKeys) {
      const zhVal = zh.toasts[key as keyof typeof zh.toasts];
      const enVal = en.toasts[key as keyof typeof en.toasts];
      expect(typeof zhVal).toBe(typeof enVal);
    }

    expect(zh.agents.autoMirrorProgressBadge(3, 25)).toBe("同步中 3/25");
    expect(en.agents.autoMirrorProgressBadge(3, 25)).toBe("Syncing 3/25");
    expect(zh.agents.autoMirrorSyncedBadge(4)).toBe("已同步 4");
    expect(en.agents.autoMirrorSyncedBadge(4)).toBe("Synced 4");
    expect(zh.agents.autoMirrorMirroredBadge(6)).toBe("已镜像 6");
    expect(en.agents.autoMirrorMirroredBadge(6)).toBe("Mirrored 6");
    expect(zh.agents.autoMirrorRetainedBadge(3)).toBe("已保留 3");
    expect(en.agents.autoMirrorRetainedBadge(3)).toBe("Kept 3");
  });

  test("formatClearAutoMirrorToast covers all report outcomes in zh-CN and en", () => {
    const zh = getTranslations("zh-CN");
    const en = getTranslations("en");

    const agyRunningZh = formatClearAutoMirrorToast(
      {
        harness: "antigravity",
        removedCount: 0,
        keptModifiedCount: 0,
        freedBytes: 0,
        antigravityRunning: true,
      },
      "Antigravity",
      zh,
    );
    expect(agyRunningZh.tone).toBe("info");
    expect(agyRunningZh.text).toContain("Cmd+Q");

    const removedAndKeptEn = formatClearAutoMirrorToast(
      {
        harness: "claude-code",
        removedCount: 1,
        keptModifiedCount: 2,
        freedBytes: 512 * 1024,
      },
      "Claude Code",
      en,
    );
    expect(removedAndKeptEn.tone).toBe("success");
    expect(removedAndKeptEn.text).toBe(
      "Cleaned 1 unmodified mirror for Claude Code (freed 512 KB), kept 2 modified",
    );

    const removedOnlyZh = formatClearAutoMirrorToast(
      {
        harness: "pi",
        removedCount: 605,
        keptModifiedCount: 0,
        freedBytes: Math.round(961.4 * 1024 * 1024),
      },
      "Pi",
      zh,
    );
    expect(removedOnlyZh.tone).toBe("success");
    expect(removedOnlyZh.text).toBe("已清理 Pi 的 605 个未修改镜像（释放 961.4 MB）");
  });

  test("renders distinct toggles, badges, live progress, Antigravity restart hint, paused controls, and hides handoff-only controls", () => {
    expect(shouldShowMirrorToggle({ harness: "claude-desktop", supportsNativeAutoMirror: false })).toBe(
      false,
    );
    expect(shouldShowMirrorToggle({ harness: "antigravity", supportsNativeAutoMirror: true })).toBe(
      true,
    );
    expect(
      shouldShowMirrorBadge({
        harness: "claude-desktop",
        autoMirrorMode: "off",
        supportsNativeAutoMirror: false,
        mirroredSessionsCount: 0,
      }),
    ).toBe(false);
    expect(
      shouldShowMirrorSubrow({
        harness: "claude-desktop",
        enabled: true,
        autoMirrorMode: "off",
        supportsNativeAutoMirror: false,
        mirroredSessionsCount: 0,
      }),
    ).toBe(false);
    expect(
      shouldShowMirrorSubrow({
        harness: "antigravity",
        enabled: true,
        autoMirrorMode: "off",
        supportsNativeAutoMirror: true,
        supportsCrossAgentMirror: false,
        mirroredSessionsCount: 0,
      }),
    ).toBe(false);
    expect(
      shouldShowMirrorSubrow({
        harness: "claude-code",
        enabled: true,
        autoMirrorMode: "off",
        supportsNativeAutoMirror: true,
        supportsCrossAgentMirror: true,
        mirroredSessionsCount: 0,
      }),
    ).toBe(true);

    const harnesses: DetectedHarnessInfo[] = [
      {
        harness: "antigravity",
        displayName: "Antigravity",
        detected: true,
        enabled: true,
        dataDir: "~/.gemini/antigravity",
        autoMirror: true,
        autoMirrorMode: "same-harness",
        supportsCrossAgentMirror: false,
        supportsNativeAutoMirror: true,
        pendingAntigravityRestart: true,
        mirroredSessionsCount: 4,
      },
      {
        harness: "claude-code",
        displayName: "Claude Code",
        detected: true,
        enabled: true,
        dataDir: "~/.claude/projects",
        autoMirror: true,
        autoMirrorMode: "same-harness",
        supportsCrossAgentMirror: true,
        supportsNativeAutoMirror: true,
        mirroredSessionsCount: 0,
      },
      {
        harness: "codex",
        displayName: "Codex",
        detected: true,
        enabled: true,
        dataDir: "~/.codex/sessions",
        autoMirror: true,
        autoMirrorMode: "cross-agent",
        supportsCrossAgentMirror: true,
        supportsNativeAutoMirror: true,
        mirroredSessionsCount: 5,
      },
      {
        harness: "pi",
        displayName: "Pi",
        detected: true,
        enabled: true,
        dataDir: "~/.pi/agent/sessions",
        autoMirror: false,
        autoMirrorMode: "off",
        supportsCrossAgentMirror: true,
        supportsNativeAutoMirror: true,
        mirroredSessionsCount: 2,
      },
      {
        harness: "claude-desktop",
        displayName: "Claude Desktop",
        detected: true,
        enabled: true,
        dataDir: "~/Library/Application Support/Claude",
        autoMirror: false,
        autoMirrorMode: "off",
        supportsCrossAgentMirror: false,
        supportsNativeAutoMirror: false,
        mirroredSessionsCount: 0,
      },
    ];

    const noop = async () => {};
    const html = renderToStaticMarkup(
      createElement(AgentsView, {
        bootstrap: null,
        harnesses,
        sessionCountsByHarness: {
          antigravity: 20,
          "claude-code": 15,
          codex: 10,
          pi: 5,
          "claude-desktop": 3,
        },
        mirrorProgressByHarness: {
          antigravity: {
            harness: "antigravity",
            completed: 3,
            total: 25,
            mirrored: 3,
            active: true,
          },
        },
        tr: getTranslations("zh-CN"),
        onToggleHarness: noop,
        onSetAutoMirrorMode: noop,
        onRunAutoMirrorNow: async () => null,
        onClearAutoMirrors: async () => null,
        onRescanHarnesses: noop,
        onOpenAgentSessions: () => {},
      }),
    );

    // Antigravity: live progress badge + 同工具同步 toggle + pending restart notice
    expect(html).toContain("同步中 3/25");
    expect(html).toContain('aria-label="Antigravity 同工具同步"');
    expect(html).toContain("新会话已同步，重启 Antigravity 后生效");

    // Claude Code (default same-harness): 跨 Agent 镜像 toggle OFF + 立即镜像 + 更多操作 overflow menu
    expect(html).toContain('aria-label="Claude Code 跨 Agent 镜像"');
    expect(html).toContain("自动镜像其他设备的同工具会话");
    expect(html).toContain('aria-label="立即镜像会话到 Claude Code"');
    expect(html).toContain('aria-label="Claude Code 更多操作"');

    // Codex (cross-agent + 5 mirrored): 已镜像 5 + 立即镜像 + overflow menu
    expect(html).toContain("已镜像 5");
    expect(html).toContain("自动同步同工具 + 跨 Agent 镜像");
    expect(html).toContain('aria-label="立即镜像会话到 Codex"');

    // Pi (paused/off + 2 retained): 已保留 2 + 开启同工具同步 + overflow menu (no 立即镜像 while paused)
    expect(html).toContain("agent-mirror-badge tabular mirrored retained");
    expect(html).toContain("已保留 2");
    expect(html).toContain('aria-label="开启 Pi 同工具同步"');
    expect(html).toContain('aria-label="Pi 更多操作"');
    expect(html).not.toContain('aria-label="立即镜像会话到 Pi"');

    // Claude Desktop (handoff-only): NO toggle pill and NO mirror/clear actions
    expect(html).not.toContain('aria-label="Claude Desktop 同工具同步"');
    expect(html).not.toContain('aria-label="Claude Desktop 跨 Agent 镜像"');
    expect(html).not.toContain('aria-label="立即镜像会话到 Claude Desktop"');
  });

  test("App.tsx wires setAutoMirrorMode, progress/reconciled events, and preserves CSS invariants", () => {
    const appTsx = readFileSync(resolve(SRC_ROOT, "App.tsx"), "utf-8");
    const agentsTsx = readFileSync(resolve(SRC_ROOT, "views/AgentsView.tsx"), "utf-8");
    const appCss = readFileSync(resolve(SRC_ROOT, "styles/app.css"), "utf-8");

    expect(appTsx).toContain("onSetAutoMirrorMode={handleSetAutoMirrorMode}");
    expect(appTsx).toContain("mirrorProgressByHarness={mirrorProgressByHarness}");
    expect(appTsx).toContain("onRunAutoMirrorNow={handleRunAutoMirrorNow}");
    expect(appTsx).toContain("onClearAutoMirrors={handleClearAutoMirrors}");
    expect(appTsx).toContain('subscribeEvent("auto-mirror:progress"');
    expect(appTsx).toContain('subscribeEvent("auto-mirror:updated"');
    expect(appTsx).toContain('subscribeEvent("auto-mirror:reconciled"');
    expect(appTsx).toContain('subscribeEvent("sessions:updated"');

    expect(agentsTsx).toContain("agent-mirror-toggle");
    expect(agentsTsx).toContain("agent-mirror-badge");
    expect(agentsTsx).toContain("agent-mirror-now-btn");
    expect(agentsTsx).toContain("agent-mirror-pause-btn");
    expect(agentsTsx).toContain("agent-mirror-resume-btn");
    expect(agentsTsx).toContain("agent-mirror-clear-btn");
    expect(agentsTsx).toContain("agent-mirror-confirm-btn");
    expect(agentsTsx).toContain("agent-mirror-cancel-btn");
    expect(agentsTsx).not.toContain("window.confirm");

    // Preserve strict single overflow-x: auto rule in app.css
    const overflowMatches = [...appCss.matchAll(/overflow-x\s*:\s*auto/g)];
    expect(overflowMatches.length).toBe(1);

    // Zero backdrop-filter on repeating agent-mirror row/button rules
    const agentCssSlice = appCss.slice(
      appCss.indexOf(".agent-connect-row"),
      appCss.indexOf(".agent-sessions-link"),
    );
    expect(agentCssSlice).not.toContain("backdrop-filter");
  });
});
