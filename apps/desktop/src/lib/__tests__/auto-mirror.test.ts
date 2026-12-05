import { afterEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
  getAutoMirrorScopeCopy,
  resolveAutoMirrorSupportsCrossAgent,
} from "../../views/AgentsView.tsx";
import { getTranslations, TRANSLATIONS } from "../i18n.ts";
import { __resetDemoStateForTests, humaApi, subscribeEvent } from "../ipc.ts";

const SRC_ROOT = resolve(import.meta.dir, "../..");

afterEach(() => {
  __resetDemoStateForTests();
});

describe("Per-Agent Auto-Mirror demo IPC round-trip", () => {
  test("seeds realistic default autoMirror fields on demo harnesses", async () => {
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

    for (const h of harnesses) {
      expect(h.autoMirror).toBe(false);
      expect(h.mirroredSessionsCount).toBe(0);
      expect(typeof h.supportsCrossAgentMirror).toBe("boolean");
    }

    expect(agy?.supportsCrossAgentMirror).toBe(false);
    expect(agyCli?.supportsCrossAgentMirror).toBe(false);
    expect(claudeDesktop?.supportsCrossAgentMirror).toBe(false);
    expect(claude?.supportsCrossAgentMirror).toBe(true);
    expect(codex?.supportsCrossAgentMirror).toBe(true);
    expect(pi?.supportsCrossAgentMirror).toBe(true);
    expect(opencode?.supportsCrossAgentMirror).toBe(true);
    expect(cursor?.supportsCrossAgentMirror).toBe(true);
  });

  test("setHarnessAutoMirror persists config, updates detected harnesses, and emits harnesses:changed", async () => {
    __resetDemoStateForTests();

    let harnessChangedEvents = 0;
    const unsub = await subscribeEvent("harnesses:changed", () => {
      harnessChangedEvents += 1;
    });

    const cfgOn = await humaApi.setHarnessAutoMirror("claude-code", true);
    expect(cfgOn.harnesses["claude-code"]?.autoMirror).toBe(true);
    expect(harnessChangedEvents).toBe(1);

    const afterOn = await humaApi.detectHarnesses();
    expect(afterOn.harnesses.find((h) => h.harness === "claude-code")?.autoMirror).toBe(true);
    expect(afterOn.harnesses.find((h) => h.harness === "antigravity")?.autoMirror).toBe(false);

    const cfgOff = await humaApi.setHarnessAutoMirror("claude-code", false);
    expect(cfgOff.harnesses["claude-code"]?.autoMirror).toBe(false);
    expect(harnessChangedEvents).toBe(2);

    const afterOff = await humaApi.detectHarnesses();
    expect(afterOff.harnesses.find((h) => h.harness === "claude-code")?.autoMirror).toBe(false);

    unsub();
  });

  test("runAutoMirrorNow increments mirroredSessionsCount, emits events, and is idempotent on repeat", async () => {
    __resetDemoStateForTests();

    let harnessChangedCount = 0;
    let sessionsUpdatedCount = 0;
    const unsubHarness = await subscribeEvent("harnesses:changed", () => {
      harnessChangedCount += 1;
    });
    const unsubSessions = await subscribeEvent("sessions:updated", () => {
      sessionsUpdatedCount += 1;
    });

    // Disabled harness yields zero mirrored sessions
    const disabledRun = await humaApi.runAutoMirrorNow("claude-code");
    expect(disabledRun).toEqual({
      mirroredCount: 0,
      skippedCount: 0,
      failedCount: 0,
      byHarness: {},
    });
    expect(sessionsUpdatedCount).toBe(0);

    // Enable autoMirror for Claude Code and run on demand
    await humaApi.setHarnessAutoMirror("claude-code", true);
    const firstRun = await humaApi.runAutoMirrorNow("claude-code");
    expect(firstRun.mirroredCount).toBeGreaterThan(0);
    expect(firstRun.failedCount).toBe(0);
    expect(firstRun.byHarness["claude-code"]).toBe(firstRun.mirroredCount);
    expect(sessionsUpdatedCount).toBe(1);
    expect(harnessChangedCount).toBeGreaterThanOrEqual(2);

    const afterFirst = await humaApi.detectHarnesses();
    expect(afterFirst.harnesses.find((h) => h.harness === "claude-code")?.mirroredSessionsCount).toBe(
      firstRun.mirroredCount,
    );

    // Repeating immediately reports up-to-date (0 newly mirrored, N skipped)
    const secondRun = await humaApi.runAutoMirrorNow("claude-code");
    expect(secondRun.mirroredCount).toBe(0);
    expect(secondRun.skippedCount).toBe(firstRun.mirroredCount);
    expect(secondRun.failedCount).toBe(0);
    expect(secondRun.byHarness).toEqual({});

    // Enable Antigravity (same-family restore) + run without harness arg to cover all-enabled pass
    await humaApi.setHarnessAutoMirror("antigravity", true);
    const allRun = await humaApi.runAutoMirrorNow();
    expect(allRun.mirroredCount).toBeGreaterThan(0);
    expect(allRun.byHarness.antigravity).toBe(allRun.mirroredCount);
    expect(allRun.byHarness["claude-code"]).toBeUndefined();
    expect(allRun.skippedCount).toBe(firstRun.mirroredCount);

    const afterAll = await humaApi.detectHarnesses();
    expect(afterAll.harnesses.find((h) => h.harness === "antigravity")?.mirroredSessionsCount).toBe(
      allRun.mirroredCount,
    );

    // Handoff-only harness (e.g. claude-desktop) skips safely without mirroring
    await humaApi.setHarnessAutoMirror("claude-desktop", true);
    const handoffRun = await humaApi.runAutoMirrorNow("claude-desktop");
    expect(handoffRun.mirroredCount).toBe(0);
    expect(handoffRun.failedCount).toBe(0);
    expect(handoffRun.byHarness).toEqual({});
    const afterHandoff = await humaApi.detectHarnesses();
    expect(
      afterHandoff.harnesses.find((h) => h.harness === "claude-desktop")?.mirroredSessionsCount,
    ).toBe(0);

    unsubHarness();
    unsubSessions();
  });
});

describe("Auto-Mirror scope copy differentiation", () => {
  test("differentiates cross-agent vs same-family scope labels in zh-CN and en", () => {
    const zh = getTranslations("zh-CN");
    const en = getTranslations("en");

    const claude = { harness: "claude-code" as const, supportsCrossAgentMirror: true };
    const antigravity = { harness: "antigravity" as const, supportsCrossAgentMirror: false };

    expect(resolveAutoMirrorSupportsCrossAgent(claude)).toBe(true);
    expect(resolveAutoMirrorSupportsCrossAgent(antigravity)).toBe(false);

    expect(getAutoMirrorScopeCopy(claude, zh)).toBe("自动镜像其他设备与跨 Agent 会话");
    expect(getAutoMirrorScopeCopy(claude, en)).toBe(
      "Auto-mirrors remote & cross-agent sessions",
    );

    expect(getAutoMirrorScopeCopy(antigravity, zh)).toBe(
      "自动落盘其他设备的同源会话（重启生效）",
    );
    expect(getAutoMirrorScopeCopy(antigravity, en)).toBe(
      "Auto-restores remote sessions from other devices (restart app to view)",
    );
  });

  test("falls back safely when supportsCrossAgentMirror is omitted", () => {
    const zh = getTranslations("zh-CN");
    expect(resolveAutoMirrorSupportsCrossAgent({ harness: "antigravity" })).toBe(false);
    expect(resolveAutoMirrorSupportsCrossAgent({ harness: "agy-cli" })).toBe(false);
    expect(resolveAutoMirrorSupportsCrossAgent({ harness: "codex" })).toBe(true);
    expect(resolveAutoMirrorSupportsCrossAgent({ harness: "opencode" })).toBe(true);

    expect(getAutoMirrorScopeCopy({ harness: "antigravity" }, zh)).toBe(
      zh.agents.autoMirrorScopeSameFamily,
    );
    expect(getAutoMirrorScopeCopy({ harness: "codex" }, zh)).toBe(
      zh.agents.autoMirrorScopeCrossAgent,
    );
  });
});

describe("Auto-Mirror i18n en <-> zh-CN parity and UI wiring", () => {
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

    // Verify formatted outputs in both locales
    expect(zh.agents.autoMirrorMirroredBadge(3)).toBe("已镜像 3");
    expect(en.agents.autoMirrorMirroredBadge(3)).toBe("Mirrored 3");
    expect(zh.toasts.autoMirrorRunMirrored(4, "Claude Code")).toBe(
      "已镜像 4 个会话到 Claude Code",
    );
    expect(en.toasts.autoMirrorRunMirrored(1, "Claude Code")).toBe(
      "Mirrored 1 session to Claude Code",
    );
    expect(en.toasts.autoMirrorRunMirrored(4, "Claude Code")).toBe(
      "Mirrored 4 sessions to Claude Code",
    );
    expect(zh.toasts.autoMirrorRunUpToDate("Claude Code")).toContain("已是最新，无需镜像");
    expect(en.toasts.autoMirrorRunUpToDate("Claude Code")).toContain("up to date");
    expect(zh.toasts.autoMirrorEnabledRestartHint("Antigravity")).toContain("重启");
    expect(en.toasts.autoMirrorEnabledRestartHint("Antigravity")).toContain("restart");
  });

  test("App.tsx wires auto-mirror handlers and sessions:updated subscription cleanly", () => {
    const appTsx = readFileSync(resolve(SRC_ROOT, "App.tsx"), "utf-8");
    const agentsTsx = readFileSync(resolve(SRC_ROOT, "views/AgentsView.tsx"), "utf-8");
    const appCss = readFileSync(resolve(SRC_ROOT, "styles/app.css"), "utf-8");

    expect(appTsx).toContain("onToggleAutoMirror={handleToggleAutoMirror}");
    expect(appTsx).toContain("onRunAutoMirrorNow={handleRunAutoMirrorNow}");
    expect(appTsx).toContain('subscribeEvent("sessions:updated"');
    expect(appTsx).toContain('harness === "antigravity"');

    expect(agentsTsx).toContain("agent-mirror-toggle");
    expect(agentsTsx).toContain("agent-mirror-badge");
    expect(agentsTsx).toContain("agent-mirror-now-btn");
    expect(agentsTsx).toContain("getAutoMirrorScopeCopy");

    // Preserve strict single overflow-x: auto rule in app.css
    const overflowMatches = [...appCss.matchAll(/overflow-x\s*:\s*auto/g)];
    expect(overflowMatches.length).toBe(1);
  });
});
