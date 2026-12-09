import { existsSync } from "node:fs";
import { resolve } from "node:path";
import { type CdpPage, HeadlessChrome, startDistServer } from "./cdp.ts";
import { buildTauriMockInitScript } from "./tauri-mock-harness.ts";

export interface CheckResult {
  name: string;
  passed: boolean;
  durationMs: number;
  detail?: string;
  error?: string;
}

export interface WheelStressMetrics {
  initialScrollHeight: number;
  scrollHeightDelta: number;
  postWheelRunawayEvents: number;
  blankFrames: number;
  minVisibleRows: number;
  maxDomItems: number;
  detailMutationsDuringScroll: number;
  rowBackdropFilterCount: number;
  rafSamples: number;
  rafP50Ms: number;
  rafP95Ms: number;
  rafMaxMs: number;
  maxScrollTopReached: number;
}

export interface DesktopE2EReport {
  ok: boolean;
  totalDurationMs: number;
  checks: CheckResult[];
  metrics: {
    bootMs: number;
    viewSwitchMs: Record<string, number>;
    wheelStress: WheelStressMetrics | null;
    consoleErrors: string[];
    pageErrors: string[];
  };
}

interface LayoutAuditResult {
  horizontalOverflowPx: number;
  clippedPills: Array<{ text: string; reason: string }>;
  remotePillDescenderClipped: Array<{ text: string; reason: string }>;
  rowBackdropFilterCount: number;
}

const DESKTOP_DIR = resolve(import.meta.dir, "..");
const DIST_DIR = resolve(DESKTOP_DIR, "dist");

const BUDGETS = {
  bootMs: 3000,
  viewSwitchMs: 500,
  maxDomItems: 48,
  minVisibleRows: 4,
  rafP95Ms: 32,
  minDetailPanelHeightPx: 40,
} as const;

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) {
    throw new Error(message);
  }
}

async function auditLayout(page: CdpPage): Promise<LayoutAuditResult> {
  return page.eval<LayoutAuditResult>(`(() => {
    const horizontalOverflowPx = Math.max(
      0,
      document.documentElement.scrollWidth - document.documentElement.clientWidth,
      document.body ? document.body.scrollWidth - document.body.clientWidth : 0,
    );

    const clippedPills = [];
    const remotePillDescenderClipped = [];
    const vw = window.innerWidth;
    const vh = window.innerHeight;

    const isVisible = (el) => {
      const style = getComputedStyle(el);
      if (style.display === "none" || style.visibility === "hidden" || Number(style.opacity) === 0) return false;
      const r = el.getBoundingClientRect();
      return r.width > 0 && r.height > 0 && r.bottom > 0 && r.top < vh && r.right > 0 && r.left < vw;
    };

    const pillEls = document.querySelectorAll(".pill, .tag-chip, .pop-status-pill, .pop-update-pill, .agent-mirror-badge");
    for (const el of pillEls) {
      if (!isVisible(el)) continue;
      const r = el.getBoundingClientRect();
      const text = (el.textContent || "").trim().slice(0, 40);
      if (r.height < 14) {
        clippedPills.push({ text, reason: "height=" + r.height.toFixed(1) + "px (<14px)" });
        continue;
      }
      if (el.scrollHeight > el.clientHeight + 3) {
        clippedPills.push({ text, reason: "scrollHeight=" + el.scrollHeight + " > clientHeight=" + el.clientHeight });
        continue;
      }
      if (r.right > vw + 1.5 || r.left < -1.5) {
        clippedPills.push({ text, reason: "viewport clip left=" + r.left.toFixed(1) + " right=" + r.right.toFixed(1) + " vw=" + vw });
        continue;
      }
      // Check immediate overflow-hidden parent (skipping virtualized viewport scroll clipping vertically)
      let parent = el.parentElement;
      for (let depth = 0; depth < 2 && parent; depth += 1, parent = parent.parentElement) {
        const ps = getComputedStyle(parent);
        if (ps.overflowX === "hidden" || ps.overflow === "hidden") {
          const pr = parent.getBoundingClientRect();
          if (pr.width > 0 && (r.right > pr.right + 2 || r.left < pr.left - 2)) {
            // Allow intentional right-truncation only if the pill itself is flex-shrunk with ellipsis
            const hasTruncChild = Boolean(el.querySelector(".truncate"));
            if (!hasTruncChild || r.right > pr.right + 3) {
              clippedPills.push({
                text,
                reason: "parent horizontal clip pillRight=" + r.right.toFixed(1) + " parentRight=" + pr.right.toFixed(1),
              });
              break;
            }
          }
        }
      }
    }

    // Specific descender clearance audit on .pill-remote-device (catches y/j/g/p/q clipping)
    const remotePills = document.querySelectorAll(".pill-remote-device");
    for (const pill of remotePills) {
      if (!isVisible(pill)) continue;
      const text = (pill.textContent || "").trim().slice(0, 40);
      const pr = pill.getBoundingClientRect();
      const span = pill.querySelector("span");
      if (!span) continue;
      const cs = getComputedStyle(span);
      const fontSize = parseFloat(cs.fontSize) || 11;
      const lineHeight = cs.lineHeight === "normal" ? fontSize * 1.25 : (parseFloat(cs.lineHeight) || fontSize);
      const sr = span.getBoundingClientRect();
      if (lineHeight < fontSize * 1.18) {
        remotePillDescenderClipped.push({
          text,
          reason: "tight line-height=" + lineHeight.toFixed(1) + "px for fontSize=" + fontSize.toFixed(1) + "px",
        });
      } else if (span.scrollHeight > span.clientHeight + 2) {
        remotePillDescenderClipped.push({
          text,
          reason: "span scrollHeight=" + span.scrollHeight + " > clientHeight=" + span.clientHeight,
        });
      } else if (sr.bottom > pr.bottom + 1 || sr.top < pr.top - 1) {
        remotePillDescenderClipped.push({
          text,
          reason: "span box [" + sr.top.toFixed(1) + "," + sr.bottom.toFixed(1) + "] exceeds pill [" + pr.top.toFixed(1) + "," + pr.bottom.toFixed(1) + "]",
        });
      }
    }

    // Zero backdrop-filter on repeating virtualized / list rows
    let rowBackdropFilterCount = 0;
    const rows = document.querySelectorAll(".session-row, .commit-row, .list-row");
    for (const row of rows) {
      const cs = getComputedStyle(row);
      const bf = cs.backdropFilter || cs.webkitBackdropFilter || "none";
      if (bf && bf !== "none") {
        rowBackdropFilterCount += 1;
      }
    }

    return { horizontalOverflowPx, clippedPills, remotePillDescenderClipped, rowBackdropFilterCount };
  })()`);
}

function assertLayoutClean(audit: LayoutAuditResult, context: string): void {
  assert(
    audit.horizontalOverflowPx === 0,
    `[${context}] Horizontal overflow detected: ${audit.horizontalOverflowPx}px`,
  );
  assert(
    audit.clippedPills.length === 0,
    `[${context}] Clipped pills detected (${audit.clippedPills.length}): ${JSON.stringify(audit.clippedPills.slice(0, 5))}`,
  );
  assert(
    audit.remotePillDescenderClipped.length === 0,
    `[${context}] Remote device pill descenders clipped (${audit.remotePillDescenderClipped.length}): ${JSON.stringify(audit.remotePillDescenderClipped.slice(0, 5))}`,
  );
  assert(
    audit.rowBackdropFilterCount === 0,
    `[${context}] Forbidden backdrop-filter found on ${audit.rowBackdropFilterCount} repeating row(s)`,
  );
}

async function clickByText(
  page: CdpPage,
  selector: string,
  textMatch: string,
  options: { exact?: boolean; container?: string } = {},
): Promise<void> {
  const clicked = await page.eval<boolean>(`(() => {
    const root = ${options.container ? `document.querySelector(${JSON.stringify(options.container)})` : "document"};
    if (!root) return false;
    const els = Array.from(root.querySelectorAll(${JSON.stringify(selector)}));
    const target = els.find((el) => {
      const txt = (el.textContent || "").trim();
      return ${options.exact ? `txt === ${JSON.stringify(textMatch)}` : `txt.includes(${JSON.stringify(textMatch)})`};
    });
    if (!target) return false;
    target.click();
    return true;
  })()`);
  assert(clicked, `Failed to click "${textMatch}" matching selector "${selector}"`);
}

async function switchSidebarNav(
  page: CdpPage,
  label: string,
  readyExpr: string,
): Promise<number> {
  const t0 = performance.now();
  await clickByText(page, ".sidebar-nav .nav-item", label);
  await page.waitFor(readyExpr, { timeoutMs: 5_000, label: `view "${label}" ready` });
  await page.waitFrames(2);
  return Math.round((performance.now() - t0) * 10) / 10;
}

async function verifyPopoverScenario(
  chrome: HeadlessChrome,
  baseUrl: string,
  theme: "dark" | "light",
  allConsoleErrors: string[],
  allPageErrors: string[],
): Promise<string> {
  const page = await chrome.newPage({
    viewport: { width: 400, height: 520, deviceScaleFactor: 1 },
    colorScheme: theme,
    initScript: buildTauriMockInitScript({ isPopover: true, locale: "zh-CN" }),
  });

  try {
    await page.goto(`${baseUrl}/?mode=popover&theme=${theme}`);
    await page.waitFor(
      `Boolean(document.querySelector(".pop-sync-card") && document.querySelector(".pop-heatmap-card") && document.querySelectorAll(".pop-heatmap-cell:not(.is-future)").length >= 150)`,
      { timeoutMs: 8_000, label: `popover (${theme}) mounted` },
    );
    await page.waitFrames(3);

    // 1. Liquid Glass fusion assertions
    const glassCheck = await page.eval<{
      syncBg: string;
      syncBgImg: string;
      syncBorderWidths: string[];
      syncShadow: string;
      heatBg: string;
      heatBgImg: string;
      heatBorderWidths: string[];
      heatShadow: string;
      modesRadius: number;
      modesBg: string;
      modeCount: number;
    }>(`(() => {
      const syncCard = document.querySelector(".pop-sync-card");
      const heatCard = document.querySelector(".pop-heatmap-card");
      const modes = document.querySelector(".pop-heatmap-modes");
      const sc = getComputedStyle(syncCard);
      const hc = getComputedStyle(heatCard);
      const mc = getComputedStyle(modes);
      return {
        syncBg: sc.backgroundColor,
        syncBgImg: sc.backgroundImage,
        syncBorderWidths: [sc.borderTopWidth, sc.borderRightWidth, sc.borderBottomWidth, sc.borderLeftWidth],
        syncShadow: sc.boxShadow,
        heatBg: hc.backgroundColor,
        heatBgImg: hc.backgroundImage,
        heatBorderWidths: [hc.borderTopWidth, hc.borderRightWidth, hc.borderBottomWidth, hc.borderLeftWidth],
        heatShadow: hc.boxShadow,
        modesRadius: parseFloat(mc.borderRadius) || 0,
        modesBg: mc.backgroundColor,
        modeCount: modes.querySelectorAll(".pop-mode-pill").length,
      };
    })()`);

    assert(
      glassCheck.syncBg === "rgba(0, 0, 0, 0)" && glassCheck.syncBgImg === "none",
      `Popover (${theme}) .pop-sync-card must be transparent, got bg=${glassCheck.syncBg} img=${glassCheck.syncBgImg}`,
    );
    assert(
      glassCheck.syncBorderWidths.every((w) => w === "0px"),
      `Popover (${theme}) .pop-sync-card border-width must be 0px, got ${glassCheck.syncBorderWidths.join(",")}`,
    );
    assert(
      glassCheck.heatBg === "rgba(0, 0, 0, 0)" && glassCheck.heatBgImg === "none",
      `Popover (${theme}) .pop-heatmap-card must be transparent, got bg=${glassCheck.heatBg} img=${glassCheck.heatBgImg}`,
    );
    assert(
      glassCheck.heatBorderWidths.every((w) => w === "0px"),
      `Popover (${theme}) .pop-heatmap-card border-width must be 0px, got ${glassCheck.heatBorderWidths.join(",")}`,
    );
    assert(
      glassCheck.modesRadius >= 100 && glassCheck.modeCount === 3 && glassCheck.modesBg !== "rgba(0, 0, 0, 0)",
      `Popover (${theme}) .pop-heatmap-modes capsule rail invalid: radius=${glassCheck.modesRadius}, bg=${glassCheck.modesBg}, count=${glassCheck.modeCount}`,
    );

    // 2. AgentSelect opens, filters by query, selects agent, and resets cleanly
    await page.eval(`document.querySelector(".pop-agent-select .agent-select-trigger").click()`);
    await page.waitFor(`Boolean(document.querySelector(".pop-agent-select .agent-select-popover"))`, {
      label: "Popover AgentSelect dropdown open",
    });
    const initialOptionsCount = await page.eval<number>(
      `document.querySelectorAll(".pop-agent-select .agent-select-option").length`,
    );
    assert(initialOptionsCount >= 10, `Expected >=10 AgentSelect options in popover, got ${initialOptionsCount}`);

    await page.setInputValue(".pop-agent-select .agent-select-search-input", "Claude");
    await page.waitFrames(2);
    const filteredLabels = await page.eval<string[]>(
      `Array.from(document.querySelectorAll(".pop-agent-select .agent-select-option")).map((el) => (el.textContent || "").trim())`,
    );
    assert(
      filteredLabels.length < initialOptionsCount && filteredLabels.some((l) => l.includes("Claude Code")),
      `Popover AgentSelect search failed: ${JSON.stringify(filteredLabels)}`,
    );
    await clickByText(page, ".pop-agent-select .agent-select-option", "Claude Code");
    await page.waitFor(
      `Boolean(document.querySelector(".pop-agent-reset-btn")) && (document.querySelector(".pop-agent-select .agent-select-label")?.textContent || "").includes("Claude Code")`,
      { label: "Popover AgentSelect selected Claude Code" },
    );
    await page.eval(`document.querySelector(".pop-agent-reset-btn").click()`);
    await page.waitFor(`!document.querySelector(".pop-agent-reset-btn")`, {
      label: "Popover AgentSelect reset to all",
    });

    // 3. Heatmap mode switching (每天 / 每周 / 累计)
    for (const label of ["每周", "累计", "每天"]) {
      await clickByText(page, ".pop-heatmap-modes .pop-mode-pill", label, { exact: true });
      await page.waitFrames(2);
      const selected = await page.eval<string>(
        `(document.querySelector('.pop-heatmap-modes .pop-mode-pill[aria-selected="true"]')?.textContent || "").trim()`,
      );
      assert(selected === label, `Popover (${theme}) heatmap mode expected "${label}", got "${selected}"`);
    }

    // 4. Hovering leftmost & rightmost edge heatmap cells keeps tooltip strictly within [0, innerWidth]
    const edgeCoords = await page.eval<{
      left: { x: number; y: number };
      right: { x: number; y: number };
    }>(`(() => {
      const cols = Array.from(document.querySelectorAll(".pop-heatmap-col"));
      const firstCell = cols[0]?.querySelector("button.pop-heatmap-cell");
      const lastCol = cols[cols.length - 1];
      const lastCells = lastCol ? Array.from(lastCol.querySelectorAll("button.pop-heatmap-cell")) : [];
      const lastCell = lastCells[lastCells.length - 1] || document.querySelectorAll("button.pop-heatmap-cell")[document.querySelectorAll("button.pop-heatmap-cell").length - 1];
      const lr = firstCell.getBoundingClientRect();
      const rr = lastCell.getBoundingClientRect();
      return {
        left: { x: lr.left + lr.width / 2, y: lr.top + lr.height / 2 },
        right: { x: rr.left + rr.width / 2, y: rr.top + rr.height / 2 },
      };
    })()`);

    for (const [side, pt] of [
      ["left-edge", edgeCoords.left],
      ["right-edge", edgeCoords.right],
    ] as const) {
      await page.hoverPoint(pt.x, pt.y);
      await page.waitFor(`Boolean(document.querySelector(".pop-heatmap-tooltip"))`, {
        label: `Popover (${theme}) ${side} heatmap tooltip`,
      });
      await page.waitFrames(2);
      const tipBox = await page.eval<{ left: number; right: number; vw: number; text: string }>(`(() => {
        const r = document.querySelector(".pop-heatmap-tooltip").getBoundingClientRect();
        return { left: r.left, right: r.right, vw: window.innerWidth, text: document.querySelector(".pop-heatmap-tooltip").textContent || "" };
      })()`);
      assert(
        tipBox.left >= -0.5 && tipBox.right <= tipBox.vw + 0.5,
        `Popover (${theme}) ${side} tooltip overflowed viewport: [${tipBox.left.toFixed(1)}, ${tipBox.right.toFixed(1)}] vs [0, ${tipBox.vw}] ("${tipBox.text}")`,
      );
    }
    await page.hoverPoint(2, 2);

    // 5. No update pill rendered at rest when upToDate
    const idleUpdatePillCount = await page.eval<number>(
      `document.querySelectorAll(".pop-update-pill").length`,
    );
    assert(
      idleUpdatePillCount === 0,
      `Popover (${theme}) should not render .pop-update-pill when upToDate, found ${idleUpdatePillCount}`,
    );

    // 6. Layout & error audit
    const audit = await auditLayout(page);
    assertLayoutClean(audit, `Popover/${theme}`);
    assert(page.consoleErrors.length === 0, `Popover (${theme}) console errors: ${page.consoleErrors.join("; ")}`);
    assert(page.pageErrors.length === 0, `Popover (${theme}) page errors: ${page.pageErrors.join("; ")}`);

    return `theme=${theme}, glass-fused, ${initialOptionsCount} agents, 3 modes, edge tooltips within [0, 400]`;
  } finally {
    allConsoleErrors.push(...page.consoleErrors);
    allPageErrors.push(...page.pageErrors);
    await page.close();
  }
}

const E2E_AVAILABLE_UPDATE_STATE = {
  phase: "available",
  currentVersion: "2.3.1",
  latestVersion: "2.3.2",
  tagName: "v2.3.2",
  releaseUrl: "https://github.com/langchou/huma/releases/tag/v2.3.2",
  assetSizeBytes: 19_293_798,
  canSelfUpdate: true,
  snoozedUntil: null,
  skippedVersion: null,
  stackedCount: 1,
  firstNewVersion: "2.3.2",
  aggregatedSections: [
    {
      title: "新功能",
      items: [{ text: "支持从菜单栏 Popover 一键跳转到桌面端更新窗口", version: "v2.3.2" }],
    },
  ],
};

async function verifyPopoverUpdateScenario(
  chrome: HeadlessChrome,
  baseUrl: string,
  theme: "dark" | "light",
  allConsoleErrors: string[],
  allPageErrors: string[],
): Promise<string> {
  const page = await chrome.newPage({
    viewport: { width: 400, height: 520, deviceScaleFactor: 1 },
    colorScheme: theme,
    initScript: buildTauriMockInitScript({
      isPopover: true,
      locale: "zh-CN",
      updateState: E2E_AVAILABLE_UPDATE_STATE,
    }),
  });

  try {
    await page.goto(`${baseUrl}/?mode=popover&theme=${theme}`);
    await page.waitFor(
      `Boolean(document.querySelector(".pop-update-pill") && document.querySelector(".pop-footer-status"))`,
      { timeoutMs: 8_000, label: `popover update pill (${theme}) mounted` },
    );
    await page.waitFrames(3);

    const footerCheck = await page.eval<{
      text: string;
      dotCount: number;
      pillRect: { left: number; right: number; top: number; bottom: number; width: number; height: number };
      statusRect: { left: number; right: number; width: number };
      shellRect: { left: number; right: number };
      overlaps: string[];
      labelClipped: boolean;
      lineHeightPx: number;
      fontSizePx: number;
    }>(`(() => {
      const pill = document.querySelector(".pop-update-pill");
      const label = pill.querySelector(".pop-update-pill-label");
      const status = document.querySelector(".pop-footer-status");
      const shell = document.querySelector(".popover-shell");
      const btns = Array.from(document.querySelectorAll(".pop-footer-actions .pop-circle-btn"));
      const pr = pill.getBoundingClientRect();
      const sr = status.getBoundingClientRect();
      const sh = shell.getBoundingClientRect();
      const lcs = getComputedStyle(label);
      const fontSizePx = parseFloat(lcs.fontSize) || 10.5;
      const lineHeightPx = lcs.lineHeight === "normal" ? fontSizePx * 1.25 : (parseFloat(lcs.lineHeight) || fontSizePx);
      const overlaps = [];
      if (sr.width > 0 && sr.right > pr.left + 0.5) {
        overlaps.push("status-vs-pill:" + sr.right.toFixed(1) + ">" + pr.left.toFixed(1));
      }
      for (let i = 0; i < btns.length; i += 1) {
        const br = btns[i].getBoundingClientRect();
        if (pr.right > br.left + 0.5 && pr.left < br.right - 0.5) {
          overlaps.push("pill-vs-btn" + i + ":" + pr.right.toFixed(1) + ">" + br.left.toFixed(1));
        }
      }
      return {
        text: (pill.textContent || "").trim(),
        dotCount: document.querySelectorAll(".pop-update-dot").length,
        pillRect: { left: pr.left, right: pr.right, top: pr.top, bottom: pr.bottom, width: pr.width, height: pr.height },
        statusRect: { left: sr.left, right: sr.right, width: sr.width },
        shellRect: { left: sh.left, right: sh.right },
        overlaps,
        labelClipped: label.scrollHeight > label.clientHeight + 2 || lineHeightPx < fontSizePx * 1.18,
        lineHeightPx,
        fontSizePx,
      };
    })()`);

    assert(
      footerCheck.text === "去更新 v2.3.2",
      `Popover (${theme}) expected .pop-update-pill text "去更新 v2.3.2", got "${footerCheck.text}"`,
    );
    assert(
      footerCheck.dotCount === 0,
      `Popover (${theme}) expected no redundant .pop-update-dot when pill is shown, got ${footerCheck.dotCount}`,
    );
    assert(
      footerCheck.overlaps.length === 0,
      `Popover (${theme}) footer overlap detected: ${footerCheck.overlaps.join(", ")}`,
    );
    assert(
      !footerCheck.labelClipped,
      `Popover (${theme}) .pop-update-pill label clipped (font=${footerCheck.fontSizePx}px, lh=${footerCheck.lineHeightPx}px)`,
    );
    assert(
      footerCheck.pillRect.left >= footerCheck.shellRect.left &&
        footerCheck.pillRect.right <= footerCheck.shellRect.right + 0.5,
      `Popover (${theme}) .pop-update-pill escaped shell bounds`,
    );

    // Verify full layout audit with .pop-update-pill visible
    const audit = await auditLayout(page);
    assertLayoutClean(audit, `PopoverUpdate/${theme}`);

    // Click .pop-update-pill -> open_main_window IPC invoked with settings/updates + openUpdateModal: true
    await page.eval(`document.querySelector(".pop-update-pill").click()`);
    await page.waitFor(
      `window.__HUMA_E2E__.ipcCalls.some((c) => c.cmd === "open_main_window" && c.args?.openUpdateModal === true)`,
      { timeoutMs: 4_000, label: `Popover (${theme}) open_main_window IPC` },
    );
    const navCall = await page.eval<{ view?: string; tab?: string; openUpdateModal?: boolean } | null>(
      `window.__HUMA_E2E__.ipcCalls.find((c) => c.cmd === "open_main_window" && c.args?.openUpdateModal === true)?.args || null`,
    );
    assert(
      navCall && navCall.view === "settings" && navCall.tab === "updates" && navCall.openUpdateModal === true,
      `Popover (${theme}) unexpected open_main_window args: ${JSON.stringify(navCall)}`,
    );

    // Live update:state-changed transitions in popover footer
    await page.eval(
      `window.__HUMA_E2E__.setUpdateState(${JSON.stringify({ ...E2E_AVAILABLE_UPDATE_STATE, phase: "downloading", bytesDownloaded: 45, totalBytes: 100 })})`,
    );
    await page.waitFor(
      `(document.querySelector(".pop-update-pill")?.textContent || "").trim() === "更新中 45%"`,
      { label: `Popover (${theme}) downloading 45% label` },
    );
    await page.eval(
      `window.__HUMA_E2E__.setUpdateState(${JSON.stringify({ ...E2E_AVAILABLE_UPDATE_STATE, phase: "readyToRestart" })})`,
    );
    await page.waitFor(
      `(document.querySelector(".pop-update-pill")?.textContent || "").trim() === "重启更新"`,
      { label: `Popover (${theme}) readyToRestart label` },
    );
    await page.eval(
      `window.__HUMA_E2E__.setUpdateState(${JSON.stringify({ ...E2E_AVAILABLE_UPDATE_STATE, phase: "error", error: "network timeout" })})`,
    );
    await page.waitFor(
      `(document.querySelector(".pop-update-pill.is-error")?.textContent || "").trim() === "重试更新"`,
      { label: `Popover (${theme}) error retry label` },
    );

    assert(page.consoleErrors.length === 0, `PopoverUpdate (${theme}) console errors: ${page.consoleErrors.join("; ")}`);
    assert(page.pageErrors.length === 0, `PopoverUpdate (${theme}) page errors: ${page.pageErrors.join("; ")}`);
    return `theme=${theme}, pill="去更新 v2.3.2", 0 overlaps, open_main_window(settings/updates, modal=true), live phases OK`;
  } finally {
    allConsoleErrors.push(...page.consoleErrors);
    allPageErrors.push(...page.pageErrors);
    await page.close();
  }
}

async function runWheelStressGate(page: CdpPage): Promise<WheelStressMetrics> {
  // Drain any trailing 1500ms App.tsx `sessions:updated` debounce scheduled by earlier scenarios
  const remainingDebounceMs = await page.eval<number>(`(() => {
    const last = window.__HUMA_E2E__?.getLastSessionsUpdatedAt?.() || 0;
    if (!last) return 0;
    return Math.max(0, 1650 - (Date.now() - last));
  })()`);
  if (remainingDebounceMs > 0) {
    await Bun.sleep(remainingDebounceMs);
  }

  // Ensure list starts at top and row 0 is selected with settled Detail Pane
  await page.eval(`(() => {
    const pane = document.querySelector(".sessions-list-pane");
    if (pane) pane.scrollTop = 0;
  })()`);
  await page.waitFrames(3);
  await page.eval(`document.querySelector(".session-row")?.click()`);
  await page.waitFor(
    `Boolean(document.querySelector(".head-tree-panel")) && !document.body.innerText.includes("正在读取会话详情")`,
    { label: "Sessions detail settled before wheel stress" },
  );
  await page.waitFrames(4);

  const paneCenter = await page.eval<{ x: number; y: number; scrollHeight: number; maxScrollTop: number }>(`(() => {
    const pane = document.querySelector(".sessions-list-pane");
    const r = pane.getBoundingClientRect();
    return {
      x: r.left + r.width / 2,
      y: r.top + r.height / 2,
      scrollHeight: pane.scrollHeight,
      maxScrollTop: Math.max(0, pane.scrollHeight - pane.clientHeight),
    };
  })()`);

  // Install rAF + MutationObserver + scrollHeight/visibility telemetry inside the page
  await page.eval(`(() => {
    const pane = document.querySelector(".sessions-list-pane");
    const detail = document.querySelector(".session-detail-pane");
    const state = {
      active: true,
      initialScrollHeight: pane.scrollHeight,
      minScrollHeight: pane.scrollHeight,
      maxScrollHeight: pane.scrollHeight,
      blankFrames: 0,
      minVisibleRows: 999,
      maxDomItems: 0,
      detailMutationsDuringScroll: 0,
      frameDeltas: [],
      maxScrollTopReached: 0,
      watchingQuiet: false,
      pausedForSetup: false,
      settledScrollTop: 0,
      postWheelRunawayEvents: 0,
      rafId: 0,
      observer: null,
    };

    const observer = new MutationObserver((records) => {
      if (state.active) {
        state.detailMutationsDuringScroll += records.length;
      }
    });
    if (detail) {
      observer.observe(detail, { childList: true, subtree: true, characterData: true, attributes: true });
    }
    state.observer = observer;

    let lastTs = performance.now();
    const tick = (now) => {
      if (!state.active) return;
      const dt = now - lastTs;
      lastTs = now;
      if (dt > 0 && dt < 2000) {
        state.frameDeltas.push(dt);
      }

      const sh = pane.scrollHeight;
      if (sh < state.minScrollHeight) state.minScrollHeight = sh;
      if (sh > state.maxScrollHeight) state.maxScrollHeight = sh;

      const st = pane.scrollTop;
      if (st > state.maxScrollTopReached) state.maxScrollTopReached = st;

      if (state.watchingQuiet && Math.abs(st - state.settledScrollTop) > 1.5) {
        state.postWheelRunawayEvents += 1;
      }

      if (!state.pausedForSetup) {
        const items = pane.querySelectorAll(".sessions-list-item");
        if (items.length > state.maxDomItems) state.maxDomItems = items.length;

        const pr = pane.getBoundingClientRect();
        let visibleCount = 0;
        for (let i = 0; i < items.length; i += 1) {
          const ir = items[i].getBoundingClientRect();
          if (ir.bottom > pr.top + 1 && ir.top < pr.bottom - 1 && ir.height > 20) {
            visibleCount += 1;
          }
        }
        if (visibleCount < state.minVisibleRows) state.minVisibleRows = visibleCount;
        if (visibleCount < 4) state.blankFrames += 1;
      }

      state.rafId = requestAnimationFrame(tick);
    };
    state.rafId = requestAnimationFrame(tick);
    window.__HUMA_WHEEL_STRESS__ = state;
  })()`);

  // Phase 1: Rapid DOWN (+150 x 20, +1200 x 10)
  for (let i = 0; i < 20; i += 1) {
    await page.wheel(paneCenter.x, paneCenter.y, 150);
    await Bun.sleep(10);
  }
  for (let i = 0; i < 10; i += 1) {
    await page.wheel(paneCenter.x, paneCenter.y, 1200);
    await Bun.sleep(12);
  }
  await page.waitFrames(2);

  // Phase 2: Rapid UP from mid-list (-150 x 20, -1200 x 10)
  for (let i = 0; i < 20; i += 1) {
    await page.wheel(paneCenter.x, paneCenter.y, -150);
    await Bun.sleep(10);
  }
  for (let i = 0; i < 10; i += 1) {
    await page.wheel(paneCenter.x, paneCenter.y, -1200);
    await Bun.sleep(12);
  }
  await page.waitFrames(2);

  // Phase 3: Position at bottom cleanly, then Rapid UP from bottom (-150 x 20, -1200 x 10)
  await page.eval(`(() => {
    window.__HUMA_WHEEL_STRESS__.pausedForSetup = true;
    const pane = document.querySelector(".sessions-list-pane");
    pane.scrollTop = pane.scrollHeight;
  })()`);
  await page.waitFrames(3);
  await page.eval(`(() => {
    window.__HUMA_WHEEL_STRESS__.pausedForSetup = false;
  })()`);

  for (let i = 0; i < 20; i += 1) {
    await page.wheel(paneCenter.x, paneCenter.y, -150);
    await Bun.sleep(10);
  }
  for (let i = 0; i < 10; i += 1) {
    await page.wheel(paneCenter.x, paneCenter.y, -1200);
    await Bun.sleep(12);
  }

  // Drain any queued synthetic wheel frames (~120ms), then arm 1000ms post-wheel runaway watch
  await Bun.sleep(120);
  await page.waitFrames(2);
  await page.eval(`(() => {
    const pane = document.querySelector(".sessions-list-pane");
    const s = window.__HUMA_WHEEL_STRESS__;
    s.settledScrollTop = pane.scrollTop;
    s.watchingQuiet = true;
  })()`);
  await Bun.sleep(1000);

  const raw = await page.eval<{
    initialScrollHeight: number;
    scrollHeightDelta: number;
    postWheelRunawayEvents: number;
    blankFrames: number;
    minVisibleRows: number;
    maxDomItems: number;
    detailMutationsDuringScroll: number;
    rowBackdropFilterCount: number;
    frameDeltas: number[];
    maxScrollTopReached: number;
  }>(`(() => {
    const s = window.__HUMA_WHEEL_STRESS__;
    s.active = false;
    cancelAnimationFrame(s.rafId);
    if (s.observer) s.observer.disconnect();
    let rowBackdropFilterCount = 0;
    for (const el of document.querySelectorAll(".session-row, .commit-row, .list-row")) {
      const cs = getComputedStyle(el);
      const bf = cs.backdropFilter || cs.webkitBackdropFilter || "none";
      if (bf && bf !== "none") rowBackdropFilterCount += 1;
    }
    return {
      initialScrollHeight: s.initialScrollHeight,
      scrollHeightDelta: s.maxScrollHeight - s.minScrollHeight,
      postWheelRunawayEvents: s.postWheelRunawayEvents,
      blankFrames: s.blankFrames,
      minVisibleRows: s.minVisibleRows === 999 ? 0 : s.minVisibleRows,
      maxDomItems: s.maxDomItems,
      detailMutationsDuringScroll: s.detailMutationsDuringScroll,
      rowBackdropFilterCount,
      frameDeltas: s.frameDeltas,
      maxScrollTopReached: Math.round(s.maxScrollTopReached),
    };
  })()`);

  const sorted = [...raw.frameDeltas].sort((a, b) => a - b);
  const percentile = (p: number) => {
    if (sorted.length === 0) return 0;
    const idx = Math.min(sorted.length - 1, Math.floor((sorted.length - 1) * p));
    return Math.round(sorted[idx] * 10) / 10;
  };

  return {
    initialScrollHeight: raw.initialScrollHeight,
    scrollHeightDelta: raw.scrollHeightDelta,
    postWheelRunawayEvents: raw.postWheelRunawayEvents,
    blankFrames: raw.blankFrames,
    minVisibleRows: raw.minVisibleRows,
    maxDomItems: raw.maxDomItems,
    detailMutationsDuringScroll: raw.detailMutationsDuringScroll,
    rowBackdropFilterCount: raw.rowBackdropFilterCount,
    rafSamples: sorted.length,
    rafP50Ms: percentile(0.5),
    rafP95Ms: percentile(0.95),
    rafMaxMs: sorted.length > 0 ? Math.round(sorted[sorted.length - 1] * 10) / 10 : 0,
    maxScrollTopReached: raw.maxScrollTopReached,
  };
}

async function verifyRemoteEntryHeadZeroOverlaps(page: CdpPage, context: string): Promise<void> {
  const overlaps = await page.eval<Array<{ remote: string; a: string; b: string; area: number }>>(`(() => {
    const found = [];
    const entries = Array.from(document.querySelectorAll(".remote-entry"));
    for (const entry of entries) {
      const head = entry.querySelector(".remote-entry-head");
      if (!head) continue;
      const remoteName = (head.querySelector("span")?.textContent || "").trim();
      const targets = Array.from(head.querySelectorAll(".pill, .tag-chip, button")).filter((el) => {
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      });
      for (let i = 0; i < targets.length; i += 1) {
        const ra = targets[i].getBoundingClientRect();
        for (let j = i + 1; j < targets.length; j += 1) {
          if (targets[i].contains(targets[j]) || targets[j].contains(targets[i])) continue;
          const rb = targets[j].getBoundingClientRect();
          const ix = Math.max(0, Math.min(ra.right, rb.right) - Math.max(ra.left, rb.left));
          const iy = Math.max(0, Math.min(ra.bottom, rb.bottom) - Math.max(ra.top, rb.top));
          if (ix > 1.5 && iy > 1.5) {
            found.push({
              remote: remoteName,
              a: (targets[i].textContent || "").trim(),
              b: (targets[j].textContent || "").trim(),
              area: Math.round(ix * iy),
            });
          }
        }
      }
    }
    return found;
  })()`);

  assert(
    overlaps.length === 0,
    `[${context}] Overlapping pills/buttons inside .remote-entry-head: ${JSON.stringify(overlaps)}`,
  );
}

async function verifyHistoryHollowMergeDots(page: CdpPage, context: string): Promise<number> {
  const dots = await page.eval<Array<{ fill: string; alpha: number }>>(`(() => {
    const circles = Array.from(document.querySelectorAll('.commit-graph-pane svg circle[r="4.6"]'));
    return circles.map((c) => {
      const fill = getComputedStyle(c).fill || c.getAttribute("fill") || "";
      let alpha = 0;
      if (fill && fill !== "none" && fill !== "transparent") {
        const m = /rgba?\\(([^)]+)\\)/.exec(fill);
        if (m) {
          const parts = m[1].split(/[,/\\s]+/).filter(Boolean);
          alpha = parts.length >= 4 ? parseFloat(parts[3]) : 1;
        } else {
          alpha = 1;
        }
      }
      return { fill, alpha };
    });
  })()`);

  assert(dots.length >= 1, `[${context}] Expected >=1 hollow merge dot in HistoryView DAG, found 0`);
  for (const dot of dots) {
    assert(
      dot.alpha >= 0.99,
      `[${context}] Hollow merge dot fill must be opaque (alpha=1), got fill="${dot.fill}" (alpha=${dot.alpha})`,
    );
  }
  return dots.length;
}

export async function runDesktopE2E(options: { skipBuild?: boolean } = {}): Promise<DesktopE2EReport> {
  const suiteStart = performance.now();
  const checks: CheckResult[] = [];
  const viewSwitchMs: Record<string, number> = {};
  const allConsoleErrors: string[] = [];
  const allPageErrors: string[] = [];
  let bootMs = 0;
  let wheelStress: WheelStressMetrics | null = null;

  const runCheck = async (name: string, fn: () => Promise<string | void>) => {
    const t0 = performance.now();
    try {
      const detail = await fn();
      checks.push({
        name,
        passed: true,
        durationMs: Math.round((performance.now() - t0) * 10) / 10,
        ...(detail ? { detail } : {}),
      });
    } catch (err) {
      checks.push({
        name,
        passed: false,
        durationMs: Math.round((performance.now() - t0) * 10) / 10,
        error: err instanceof Error ? err.message : String(err),
      });
    }
  };

  // Ensure production dist bundle exists
  if (!options.skipBuild || !existsSync(resolve(DIST_DIR, "index.html"))) {
    const buildProc = Bun.spawnSync(["bun", "run", "build"], {
      cwd: DESKTOP_DIR,
      stdout: "pipe",
      stderr: "pipe",
    });
    if (buildProc.exitCode !== 0) {
      throw new Error(
        `Failed to build apps/desktop (exit ${buildProc.exitCode}):\n${buildProc.stderr.toString()}`,
      );
    }
  }

  const server = startDistServer(DIST_DIR);
  let chrome: HeadlessChrome | null = null;

  try {
    chrome = await HeadlessChrome.launch();

    // -------------------------------------------------------------------------
    // Scenario 1: Menubar Popover (400x520, Dark & Light)
    // -------------------------------------------------------------------------
    await runCheck("Menubar Popover — Dark (400×520)", () =>
      verifyPopoverScenario(chrome!, server.url, "dark", allConsoleErrors, allPageErrors),
    );
    await runCheck("Menubar Popover — Light (400×520)", () =>
      verifyPopoverScenario(chrome!, server.url, "light", allConsoleErrors, allPageErrors),
    );
    await runCheck("Menubar Popover Update Pill — Dark (400×520)", () =>
      verifyPopoverUpdateScenario(chrome!, server.url, "dark", allConsoleErrors, allPageErrors),
    );
    await runCheck("Menubar Popover Update Pill — Light (400×520)", () =>
      verifyPopoverUpdateScenario(chrome!, server.url, "light", allConsoleErrors, allPageErrors),
    );

    // -------------------------------------------------------------------------
    // Main Desktop App Page (1200x820 Dark primary pass + Light sweep)
    // -------------------------------------------------------------------------
    const mainPage = await chrome.newPage({
      viewport: { width: 1200, height: 820, deviceScaleFactor: 1 },
      colorScheme: "dark",
      initScript: buildTauriMockInitScript({ isPopover: false, locale: "zh-CN" }),
    });

    try {
      // Scenario 2: Boot + OverviewView (1200x820 Dark)
      await runCheck("Boot & OverviewView — Dark (1200×820)", async () => {
        const tBoot = performance.now();
        await mainPage.goto(`${server.url}/?theme=dark`);
        await mainPage.waitFor(
          `Boolean(document.querySelector(".ov-jump-grid") && document.querySelector(".ov-agents-grid") && document.querySelector(".ov-pulse-card")) && Array.from(document.querySelectorAll(".sidebar-nav .nav-badge")).some((b) => (b.textContent || "").trim() === "850")`,
          { timeoutMs: 8_000, label: "OverviewView boot interactive with 850 sessions" },
        );
        await mainPage.waitFrames(2);
        bootMs = Math.round((performance.now() - tBoot) * 10) / 10;
        assert(
          bootMs < BUDGETS.bootMs,
          `Boot latency ${bootMs}ms exceeded budget ${BUDGETS.bootMs}ms`,
        );

        // Verify approved 2-column floating island shell + borderless Overview craft + Kubai icons
        const ovCheck = await mainPage.eval<{
          hasTransportBar: boolean;
          navItems: string[];
          hasSearchBtn: boolean;
          hasSyncAnchor: boolean;
          primaryCtaBg: string;
          jumpCardsCount: number;
          jumpCardBorder: string;
          agentTilesCount: number;
          pulseCardBorder: string;
          heatCellsCount: number;
          storageRailVisible: boolean;
          kubaiSvgCount: number;
        }>(`(() => {
          const navItems = Array.from(document.querySelectorAll(".sidebar-nav .nav-item .nav-item-left > .truncate")).map((el) => (el.textContent || "").trim());
          const cta = document.querySelector(".ov-sync-primary-btn");
          const jumpCard = document.querySelector(".ov-jump-card");
          const pulseCard = document.querySelector(".ov-pulse-card");
          const storageRail = document.querySelector(".ov-pulse-storage");
          return {
            hasTransportBar: Boolean(document.querySelector(".sync-transport-bar")),
            navItems,
            hasSearchBtn: Boolean(document.querySelector(".sidebar-search-btn")),
            hasSyncAnchor: Boolean(document.querySelector(".side-sync-anchor")),
            primaryCtaBg: cta ? getComputedStyle(cta).backgroundColor : "",
            jumpCardsCount: document.querySelectorAll(".ov-jump-card").length,
            jumpCardBorder: jumpCard ? getComputedStyle(jumpCard).borderTopWidth : "",
            agentTilesCount: document.querySelectorAll(".ov-agent-tile").length,
            pulseCardBorder: pulseCard ? getComputedStyle(pulseCard).borderTopWidth : "",
            heatCellsCount: document.querySelectorAll(".ov-heatmap button.pop-heatmap-cell").length,
            storageRailVisible: Boolean(storageRail && storageRail.getBoundingClientRect().width >= 180),
            kubaiSvgCount: document.querySelectorAll("[data-kubai-trigger] svg").length,
          };
        })()`);

        assert(!ovCheck.hasTransportBar, "Legacy .sync-transport-bar must be removed");
        assert(
          ovCheck.navItems.length === 5 &&
            ovCheck.navItems[0] === "总览" &&
            ovCheck.navItems[1] === "会话" &&
            ovCheck.navItems[2] === "Agent" &&
            ovCheck.navItems[3] === "存储与版本" &&
            ovCheck.navItems[4] === "设置",
          `Expected 5-item sidebar nav [总览, 会话, Agent, 存储与版本, 设置], got ${JSON.stringify(ovCheck.navItems)}`,
        );
        assert(
          ovCheck.hasSearchBtn && ovCheck.hasSyncAnchor && ovCheck.kubaiSvgCount >= 5,
          `Sidebar quick search / sync anchor / kubai icons missing: ${JSON.stringify(ovCheck)}`,
        );
        assert(
          ovCheck.primaryCtaBg === "rgb(255, 255, 255)",
          `Overview dark primary CTA must be monochrome white rgb(255, 255, 255), got ${ovCheck.primaryCtaBg}`,
        );
        assert(
          ovCheck.jumpCardsCount >= 4 &&
            ovCheck.jumpCardBorder === "0px" &&
            ovCheck.agentTilesCount >= 5 &&
            ovCheck.pulseCardBorder === "0px" &&
            ovCheck.storageRailVisible,
          `Overview borderless craft check failed: ${JSON.stringify(ovCheck)}`,
        );
        assert(ovCheck.heatCellsCount >= 150, `Expected >=150 heatmap cells in Overview, got ${ovCheck.heatCellsCount}`);

        // Activity mode switching (每周 / 累计 / 柱状 [24 bars] / 每天)
        for (const label of ["每周", "累计", "柱状", "每天"]) {
          await clickByText(mainPage, ".ov-pulse-modes .pop-mode-pill", label, { exact: true });
          await mainPage.waitFrames(2);
          const sel = await mainPage.eval<string>(
            `(document.querySelector('.ov-pulse-modes .pop-mode-pill[aria-selected="true"]')?.textContent || "").trim()`,
          );
          assert(sel === label, `Overview activity mode expected "${label}", got "${sel}"`);
          if (label === "柱状") {
            const barsCount = await mainPage.eval<number>(
              `document.querySelectorAll(".ov-histogram .pop-bar-col").length`,
            );
            assert(barsCount === 24, `Expected 24 histogram bars in Overview 柱状 tab, got ${barsCount}`);
          }
        }

        assertLayoutClean(await auditLayout(mainPage), "OverviewView/dark");

        // Verify Sidebar quick-search button focuses #sessions-search-input
        await mainPage.eval(`document.querySelector(".sidebar-search-btn").click()`);
        await mainPage.waitFor(
          `document.activeElement?.id === "sessions-search-input"`,
          { timeoutMs: 4_000, label: "Sidebar search focused #sessions-search-input" },
        );
        await switchSidebarNav(mainPage, "总览", `Boolean(document.querySelector(".ov-jump-grid"))`);

        // Verify Overview 最近会话 card jump -> SessionsView selects exact session
        const clickedRecentTitle = await mainPage.eval<string>(`(() => {
          const cards = document.querySelectorAll(".ov-jump-card");
          const card = cards[1] || cards[0];
          const title = (card.querySelector(".ov-jump-title")?.textContent || "").trim();
          card.click();
          return title;
        })()`);
        await mainPage.waitFor(
          `(document.querySelector(".session-detail-pane h2")?.textContent || "").trim() === ${JSON.stringify(clickedRecentTitle)}`,
          { timeoutMs: 5_000, label: `Overview jump opened "${clickedRecentTitle}"` },
        );
        await switchSidebarNav(mainPage, "总览", `Boolean(document.querySelector(".ov-pulse-card"))`);

        // Click 管理上游与加密 → -> 存储与版本 (云端上游) -> back to OverviewView
        await clickByText(mainPage, ".ov-storage-link", "管理上游");
        await mainPage.waitFor(
          `(document.querySelector(".page-title")?.textContent || "").trim() === "存储与版本" && document.querySelector("#storage-tab-remotes")?.getAttribute("aria-selected") === "true"`,
          { label: "Overview -> Storage & History (Remotes tab)" },
        );
        viewSwitchMs.overview = await switchSidebarNav(
          mainPage,
          "总览",
          `Boolean(document.querySelector(".ov-pulse-card"))`,
        );
        assert(
          viewSwitchMs.overview < BUDGETS.viewSwitchMs,
          `Switch to OverviewView took ${viewSwitchMs.overview}ms (budget <${BUDGETS.viewSwitchMs}ms)`,
        );

        return `boot=${bootMs}ms, 5-item nav, monochrome CTA, ${ovCheck.jumpCardsCount} recent + ${ovCheck.agentTilesCount} agent tiles + ${ovCheck.heatCellsCount} heatmap cells + 24 bars, search/jump/storage round-trip OK`;
      });

      // Scenario 3: AgentsView (1200x820 Dark)
      await runCheck("AgentsView — Default Device Sync, Opt-in Cross-Agent Mirror & Progress", async () => {
        viewSwitchMs.agents = await switchSidebarNav(
          mainPage,
          "Agent",
          `document.querySelectorAll(".agent-connect-row.connected").length >= 10`,
        );
        assert(
          viewSwitchMs.agents < BUDGETS.viewSwitchMs,
          `Switch to AgentsView took ${viewSwitchMs.agents}ms (budget <${BUDGETS.viewSwitchMs}ms)`,
        );

        // 1. Verify always-visible 3-mode segmented control on Antigravity & Claude Code,
        //    unified 立即镜像 action + overflow menu (no redundant idle badge when mirroredCount === 0),
        //    and verify handoff-only Claude Desktop renders NO mode switcher, badge, or subrow.
        const defaultsCheck = await mainPage.eval<{
          subtitleText: string;
          rowBorder: string;
          agyMode: string;
          agySameChecked: string;
          agyCrossDisabled: boolean;
          agySegOpacity: string;
          agyBadge: string;
          agyMirrorBtnEnabled: boolean;
          claudeMode: string;
          claudeSameChecked: string;
          claudeCrossChecked: string;
          claudeCrossDisabled: boolean;
          claudeBadge: string;
          claudeMirrorBtnEnabled: boolean;
          claudeHasOverflowBtn: boolean;
          handoffHasSeg: boolean;
          handoffHasBadge: boolean;
          handoffHasSubrow: boolean;
          handoffHint: string;
        }>(`(() => {
          const agyRow = document.querySelector('.agent-connect-row[data-harness="antigravity"]');
          const claudeRow = document.querySelector('.agent-connect-row[data-harness="claude-code"]');
          const handoffRow = document.querySelector('.agent-connect-row[data-harness="claude-desktop"]');
          const agySeg = agyRow?.querySelector(".agent-mode-seg");
          const agySame = agyRow?.querySelector('button[aria-label="Antigravity 同工具同步"]');
          const agyCross = agyRow?.querySelector('button[aria-label="Antigravity 跨 Agent 镜像"]');
          const agyMirrorBtn = agyRow?.querySelector('button[aria-label="立即镜像会话到 Antigravity"]');
          const claudeSame = claudeRow?.querySelector('button[aria-label="Claude Code 同工具同步"]');
          const claudeCross = claudeRow?.querySelector('button[aria-label="Claude Code 跨 Agent 镜像"]');
          const claudeMirrorBtn = claudeRow?.querySelector('button[aria-label="立即镜像会话到 Claude Code"]');
          return {
            subtitleText: (document.querySelector(".mg-view-agents .page-subtitle")?.textContent || "").trim(),
            rowBorder: agyRow ? getComputedStyle(agyRow).borderTopWidth : "",
            agyMode: agyRow?.getAttribute("data-auto-mirror-mode") || "",
            agySameChecked: agySame?.getAttribute("aria-checked") || "",
            agyCrossDisabled: Boolean(agyCross?.disabled),
            agySegOpacity: agySeg ? getComputedStyle(agySeg).opacity : "",
            agyBadge: (agyRow?.querySelector(".agent-mirror-badge")?.textContent || "").trim(),
            agyMirrorBtnEnabled: Boolean(agyMirrorBtn && !agyMirrorBtn.disabled),
            claudeMode: claudeRow?.getAttribute("data-auto-mirror-mode") || "",
            claudeSameChecked: claudeSame?.getAttribute("aria-checked") || "",
            claudeCrossChecked: claudeCross?.getAttribute("aria-checked") || "",
            claudeCrossDisabled: Boolean(claudeCross?.disabled),
            claudeBadge: (claudeRow?.querySelector(".agent-mirror-badge")?.textContent || "").trim(),
            claudeMirrorBtnEnabled: Boolean(claudeMirrorBtn && !claudeMirrorBtn.disabled),
            claudeHasOverflowBtn: Boolean(claudeRow?.querySelector('button[aria-label="Claude Code 更多操作"]')),
            handoffHasSeg: Boolean(handoffRow?.querySelector(".agent-mode-seg")),
            handoffHasBadge: Boolean(handoffRow?.querySelector(".agent-mirror-badge")),
            handoffHasSubrow: Boolean(handoffRow?.querySelector(".agent-mirror-subrow")),
            handoffHint: (handoffRow?.querySelector(".mg-handoff-hint")?.textContent || "").trim(),
          };
        })()`);

        assert(
          defaultsCheck.subtitleText.includes("自动备份") && defaultsCheck.rowBorder === "0px",
          `Agents borderless row / subtitle copy check failed: ${JSON.stringify(defaultsCheck)}`,
        );
        assert(
          defaultsCheck.agyMode === "same-harness" &&
            defaultsCheck.agySameChecked === "true" &&
            defaultsCheck.agyCrossDisabled &&
            defaultsCheck.agySegOpacity === "1" &&
            defaultsCheck.agyBadge === "" &&
            defaultsCheck.agyMirrorBtnEnabled,
          `Antigravity default same-harness state invalid: ${JSON.stringify(defaultsCheck)}`,
        );
        assert(
          defaultsCheck.claudeMode === "same-harness" &&
            defaultsCheck.claudeSameChecked === "true" &&
            defaultsCheck.claudeCrossChecked === "false" &&
            !defaultsCheck.claudeCrossDisabled &&
            defaultsCheck.claudeBadge === "" &&
            defaultsCheck.claudeMirrorBtnEnabled &&
            defaultsCheck.claudeHasOverflowBtn,
          `Claude Code default same-harness state invalid: ${JSON.stringify(defaultsCheck)}`,
        );
        assert(
          !defaultsCheck.handoffHasSeg &&
            !defaultsCheck.handoffHasBadge &&
            !defaultsCheck.handoffHasSubrow &&
            defaultsCheck.handoffHint.includes("HANDOFF"),
          `Handoff-only Claude Desktop must render hint only without mode seg/badge/subrow: ${JSON.stringify(defaultsCheck)}`,
        );

        // 2. Live progress badge rendering via auto-mirror:progress event on Antigravity
        await mainPage.eval(
          `window.__HUMA_E2E__.emitEvent("auto-mirror:progress", { harness: "antigravity", completed: 3, total: 25, mirrored: 3, active: true })`,
        );
        await mainPage.waitFor(
          `(() => {
            const badge = document.querySelector('.agent-connect-row[data-harness="antigravity"] .agent-mirror-badge.syncing');
            return Boolean(badge && (badge.textContent || "").trim() === "同步中 3/25");
          })()`,
          { label: "Antigravity live progress badge 同步中 3/25" },
        );
        assertLayoutClean(await auditLayout(mainPage), "AgentsView/dark/live-progress");

        await mainPage.eval(
          `window.__HUMA_E2E__.emitEvent("auto-mirror:progress", { harness: "antigravity", completed: 25, total: 25, mirrored: 25, active: false })`,
        );
        await mainPage.waitFor(
          `!document.querySelector('.agent-connect-row[data-harness="antigravity"] .agent-mirror-badge.syncing')`,
          { label: "Antigravity live progress badge cleared on active:false" },
        );

        // 3. Antigravity 立即镜像 -> badge 已镜像 4 + pendingAntigravityRestart inline notice -> cleared on auto-mirror:reconciled
        await mainPage.eval(`document.querySelector('button[aria-label="立即镜像会话到 Antigravity"]').click()`);
        await mainPage.waitFor(
          `(() => {
            const row = document.querySelector('.agent-connect-row[data-harness="antigravity"]');
            const badge = row?.querySelector(".agent-mirror-badge.mirrored");
            const restart = row?.querySelector(".agent-mirror-scope.restart-pending");
            return Boolean(badge && (badge.textContent || "").trim() === "已镜像 4" && restart);
          })()`,
          { label: "Antigravity mirrored badge & pending restart notice" },
        );
        await mainPage.waitFrames(2);

        const agyRestartCheck = await mainPage.eval<{
          runCalled: boolean;
          restartText: string;
          toastText: string;
        }>(`(() => {
          const calls = window.__HUMA_E2E__.ipcCalls;
          const row = document.querySelector('.agent-connect-row[data-harness="antigravity"]');
          return {
            runCalled: calls.some((c) => c.cmd === "run_auto_mirror_now" && c.args?.harness === "antigravity"),
            restartText: (row?.querySelector(".agent-mirror-scope-text.restart")?.textContent || "").trim(),
            toastText: (document.querySelector(".toast")?.textContent || "").trim(),
          };
        })()`);
        assert(agyRestartCheck.runCalled, "run_auto_mirror_now IPC not invoked for antigravity");
        assert(
          agyRestartCheck.restartText.includes("重启 Antigravity") &&
            agyRestartCheck.toastText.includes("重启"),
          `Antigravity pending restart hint missing: ${JSON.stringify(agyRestartCheck)}`,
        );

        // Simulate LS exit clearing pendingAntigravityRestart via auto-mirror:reconciled
        await mainPage.eval(`window.__HUMA_E2E__.setPendingAntigravityRestart(false)`);
        await mainPage.waitFor(
          `!document.querySelector('.agent-connect-row[data-harness="antigravity"] .agent-mirror-scope.restart-pending')`,
          { label: "Antigravity pending restart hint cleared via auto-mirror:reconciled" },
        );

        // Switch Antigravity to 仅备份 (off) -> retained 已保留 4 + disabled 立即镜像 -> back to 同工具 -> 已镜像 4
        await mainPage.eval(`document.querySelector('button[aria-label="Antigravity 仅备份"]').click()`);
        await mainPage.waitFor(
          `(() => {
            const row = document.querySelector('.agent-connect-row[data-harness="antigravity"]');
            const badge = row?.querySelector(".agent-mirror-badge.mirrored.retained");
            const mirrorBtn = row?.querySelector('button[aria-label="立即镜像会话到 Antigravity"]');
            return Boolean(badge && (badge.textContent || "").trim() === "已保留 4" && mirrorBtn?.disabled);
          })()`,
          { label: "Antigravity switched to 仅备份 with retained badge & disabled mirror button" },
        );
        await mainPage.eval(`document.querySelector('button[aria-label="Antigravity 同工具同步"]').click()`);
        await mainPage.waitFor(
          `(() => {
            const row = document.querySelector('.agent-connect-row[data-harness="antigravity"]');
            const badge = row?.querySelector(".agent-mirror-badge.mirrored.same-harness");
            const mirrorBtn = row?.querySelector('button[aria-label="立即镜像会话到 Antigravity"]');
            return Boolean(badge && (badge.textContent || "").trim() === "已镜像 4" && mirrorBtn && !mirrorBtn.disabled);
          })()`,
          { label: "Antigravity switched back to 同工具同步" },
        );

        const agyModeCalls = await mainPage.eval<{ offCalled: boolean; onCalled: boolean }>(`(() => {
          const calls = window.__HUMA_E2E__.ipcCalls;
          return {
            offCalled: calls.some((c) => c.cmd === "set_harness_auto_mirror_mode" && c.args?.harness === "antigravity" && c.args?.mode === "off"),
            onCalled: calls.some((c) => c.cmd === "set_harness_auto_mirror_mode" && c.args?.harness === "antigravity" && c.args?.mode === "same-harness"),
          };
        })()`);
        assert(
          agyModeCalls.offCalled && agyModeCalls.onCalled,
          `Antigravity set_harness_auto_mirror_mode IPC missing: ${JSON.stringify(agyModeCalls)}`,
        );

        // 4. Opt-in 跨 Agent 镜像 on Claude Code via 3-mode seg -> 立即镜像 -> 已镜像 6 -> switch back to 同工具
        await mainPage.eval(`document.querySelector('button[aria-label="Claude Code 跨 Agent 镜像"]').click()`);
        await mainPage.waitFor(
          `document.querySelector('button[aria-label="Claude Code 跨 Agent 镜像"]')?.getAttribute("aria-checked") === "true"`,
          { label: "Claude Code cross-agent radio active" },
        );
        const claudeCrossCheck = await mainPage.eval<{
          ipcInvoked: boolean;
          modeAttr: string;
          checked: string;
        }>(`(() => {
          const calls = window.__HUMA_E2E__.ipcCalls;
          const row = document.querySelector('.agent-connect-row[data-harness="claude-code"]');
          return {
            ipcInvoked: calls.some((c) => c.cmd === "set_harness_auto_mirror_mode" && c.args?.harness === "claude-code" && c.args?.mode === "cross-agent"),
            modeAttr: row?.getAttribute("data-auto-mirror-mode") || "",
            checked: row?.querySelector('button[aria-label="Claude Code 跨 Agent 镜像"]')?.getAttribute("aria-checked") || "",
          };
        })()`);
        assert(
          claudeCrossCheck.ipcInvoked &&
            claudeCrossCheck.modeAttr === "cross-agent" &&
            claudeCrossCheck.checked === "true",
          `Claude Code cross-agent opt-in failed: ${JSON.stringify(claudeCrossCheck)}`,
        );

        await mainPage.eval(`document.querySelector('button[aria-label="立即镜像会话到 Claude Code"]').click()`);
        await mainPage.waitFor(
          `(() => {
            const badge = document.querySelector('.agent-connect-row[data-harness="claude-code"] .agent-mirror-badge.mirrored.cross-agent');
            return Boolean(badge && (badge.textContent || "").trim() === "已镜像 6");
          })()`,
          { label: "Claude Code badge transitions to 已镜像 6" },
        );

        // Audit dark layout @1200x820 & @880x820 with active mirrored badges & actions
        assertLayoutClean(await auditLayout(mainPage), "AgentsView/dark/1200x820");
        await mainPage.setViewport({ width: 880, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(2);
        const overlapCheck880 = await mainPage.eval<string[]>(`(() => {
          const issues = [];
          for (const row of document.querySelectorAll(".agent-connect-row.connected")) {
            const top = row.querySelector(".agent-connect-row-top");
            if (top) {
              const main = top.querySelector(".agent-connect-main");
              const actions = top.querySelector(".agent-connect-actions");
              if (main && actions) {
                const mr = main.getBoundingClientRect();
                const ar = actions.getBoundingClientRect();
                if (mr.right > ar.left + 1) {
                  issues.push("top-overlap:" + row.getAttribute("data-harness"));
                }
              }
              const badge = top.querySelector(".agent-mirror-badge");
              if (badge && actions) {
                const br = badge.getBoundingClientRect();
                const ar = actions.getBoundingClientRect();
                if (br.right > ar.left + 1) {
                  issues.push("badge-overlap-actions:" + row.getAttribute("data-harness"));
                }
              }
            }
            const sub = row.querySelector(".agent-mirror-subrow");
            if (!sub) continue;
            const sr = sub.getBoundingClientRect();
            const btns = [...sub.querySelectorAll("button")];
            for (const b of btns) {
              const br = b.getBoundingClientRect();
              if (br.right > sr.right + 1.5 || br.left < sr.left - 1.5) {
                issues.push("clipped:" + (b.textContent || "").trim());
              }
            }
            for (let i = 0; i < btns.length - 1; i += 1) {
              const a = btns[i].getBoundingClientRect();
              const b = btns[i + 1].getBoundingClientRect();
              if (a.right > b.left + 0.5) {
                issues.push("overlap:" + (btns[i].textContent || "").trim() + "/" + (btns[i + 1].textContent || "").trim());
              }
            }
          }
          return issues;
        })()`);
        assert(
          overlapCheck880.length === 0,
          `AgentsView row/subrow clip or overlap @880px: ${overlapCheck880.join(", ")}`,
        );
        assertLayoutClean(await auditLayout(mainPage), "AgentsView/dark/880x820");
        await mainPage.setViewport({ width: 1200, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(2);

        // Switch Claude Code back to 同工具 -> same-harness (已镜像 6)
        await mainPage.eval(`document.querySelector('button[aria-label="Claude Code 同工具同步"]').click()`);
        await mainPage.waitFor(
          `(() => {
            const row = document.querySelector('.agent-connect-row[data-harness="claude-code"]');
            const badge = row?.querySelector(".agent-mirror-badge.mirrored.same-harness");
            return Boolean(badge && (badge.textContent || "").trim() === "已镜像 6");
          })()`,
          { label: "Claude Code switched back from cross-agent to same-harness" },
        );

        // 5. Switch Claude Code directly to 仅备份 -> mode=off, retained 已保留 6 + disabled 立即镜像
        await mainPage.eval(`document.querySelector('button[aria-label="Claude Code 仅备份"]').click()`);
        await mainPage.waitFor(
          `(() => {
            const row = document.querySelector('.agent-connect-row[data-harness="claude-code"]');
            const badge = row?.querySelector(".agent-mirror-badge.mirrored.retained");
            const mirrorBtn = row?.querySelector('button[aria-label="立即镜像会话到 Claude Code"]');
            return Boolean(badge && (badge.textContent || "").trim() === "已保留 6" && mirrorBtn?.disabled);
          })()`,
          { label: "Claude Code switched to 仅备份 with retained badge & disabled mirror button" },
        );

        const claudeOffState = await mainPage.eval<{
          pauseCalled: boolean;
          hintText: string;
        }>(`(() => {
          const calls = window.__HUMA_E2E__.ipcCalls;
          const row = document.querySelector('.agent-connect-row[data-harness="claude-code"]');
          return {
            pauseCalled: calls.some((c) => c.cmd === "set_harness_auto_mirror_mode" && c.args?.harness === "claude-code" && c.args?.mode === "off"),
            hintText: (row?.querySelector(".agent-mirror-scope-text")?.textContent || "").trim(),
          };
        })()`);
        assert(claudeOffState.pauseCalled, "set_harness_auto_mirror_mode(off) IPC not invoked for claude-code");
        assert(
          claudeOffState.hintText.includes("已保留") && claudeOffState.hintText.includes("6"),
          `Claude Code paused retained hint unexpected: "${claudeOffState.hintText}"`,
        );

        // 6. Two-step inline confirm exclusivity & clean flow via ••• overflow menu
        await mainPage.eval(`document.querySelector('button[aria-label="Antigravity 更多操作"]').click()`);
        await mainPage.waitFor(
          `Boolean(document.querySelector('button[aria-label="清理 Antigravity 的未修改副本"]'))`,
          { label: "Antigravity overflow menu open with clean option" },
        );
        await mainPage.eval(`document.querySelector('button[aria-label="清理 Antigravity 的未修改副本"]').click()`);
        await mainPage.waitFor(
          `Boolean(document.querySelector('button[aria-label="确认清理 Antigravity 的未修改副本"]'))`,
          { label: "Antigravity inline confirm open" },
        );
        await mainPage.eval(`document.querySelector('button[aria-label="Claude Code 更多操作"]').click()`);
        await mainPage.waitFor(
          `Boolean(document.querySelector('button[aria-label="清理 Claude Code 的未修改副本"]'))`,
          { label: "Claude Code overflow menu open with clean option" },
        );
        await mainPage.eval(`document.querySelector('button[aria-label="清理 Claude Code 的未修改副本"]').click()`);
        await mainPage.waitFor(
          `Boolean(document.querySelector('button[aria-label="确认清理 Claude Code 的未修改副本"]'))`,
          { label: "Claude Code inline confirm switched exclusively" },
        );
        const confirmState = await mainPage.eval<{
          confirmCount: number;
          hasCancel: boolean;
          hintText: string;
        }>(`(() => {
          const btn = document.querySelector('button[aria-label="确认清理 Claude Code 的未修改副本"]');
          const row = btn ? btn.closest(".agent-connect-row") : null;
          return {
            confirmCount: document.querySelectorAll(".agent-mirror-confirm-btn").length,
            hasCancel: Boolean(document.querySelector('button[aria-label="取消清理 Claude Code 的副本"]')),
            hintText: (row?.querySelector(".agent-mirror-scope-text.confirm")?.textContent || "").trim(),
          };
        })()`);
        assert(
          confirmState.confirmCount === 1 && confirmState.hasCancel && confirmState.hintText.includes("未修改"),
          `Inline confirm invariant failed: ${JSON.stringify(confirmState)}`,
        );
        assertLayoutClean(await auditLayout(mainPage), "AgentsView/dark/confirm");

        // Confirm cleaning Claude Code copies -> badge cleared, toast shows freed MB, 仅备份 radio remains active
        await mainPage.eval(`document.querySelector('button[aria-label="确认清理 Claude Code 的未修改副本"]').click()`);
        await mainPage.waitFor(
          `(() => {
            const row = document.querySelector('.agent-connect-row[data-harness="claude-code"]');
            return Boolean(row && !row.querySelector(".agent-mirror-badge") && row.querySelector('button[aria-label="Claude Code 仅备份"]')?.getAttribute("aria-checked") === "true");
          })()`,
          { label: "Claude Code badge cleared after clean while 仅备份 remains selected" },
        );
        await mainPage.waitFrames(2);

        const clearVerify = await mainPage.eval<{
          clearCalled: boolean;
          toastText: string;
          agyStillMirrored: boolean;
        }>(`(() => {
          const calls = window.__HUMA_E2E__.ipcCalls;
          const agyBadge = document.querySelector('.agent-connect-row[data-harness="antigravity"] .agent-mirror-badge')?.textContent || "";
          return {
            clearCalled: calls.some((c) => c.cmd === "clear_harness_auto_mirrors" && c.args?.harness === "claude-code"),
            toastText: (document.querySelector(".toast")?.textContent || "").trim(),
            agyStillMirrored: /已镜像\\s+4/.test(agyBadge),
          };
        })()`);
        assert(clearVerify.clearCalled, "clear_harness_auto_mirrors IPC not invoked for claude-code");
        assert(
          clearVerify.toastText.includes("已清理 Claude Code 的 6 个未修改镜像") &&
            clearVerify.toastText.includes("MB"),
          `Unexpected clear toast text: "${clearVerify.toastText}"`,
        );
        assert(clearVerify.agyStillMirrored, "Antigravity mirrored badge should remain untouched");

        // Resume Claude Code back to 同工具 and re-arm Antigravity pending restart for the Light sweep
        await mainPage.eval(`document.querySelector('button[aria-label="Claude Code 同工具同步"]').click()`);
        await mainPage.waitFor(
          `(() => {
            const btn = document.querySelector('button[aria-label="立即镜像会话到 Claude Code"]');
            return Boolean(btn && !btn.disabled);
          })()`,
          { label: "Claude Code resumed to same-harness" },
        );
        await mainPage.eval(`window.__HUMA_E2E__.setPendingAntigravityRestart(true)`);
        await mainPage.waitFor(
          `Boolean(document.querySelector('.agent-connect-row[data-harness="antigravity"] .agent-mirror-scope.restart-pending'))`,
          { label: "Antigravity restart notice armed for Light theme sweep" },
        );

        assertLayoutClean(await auditLayout(mainPage), "AgentsView/dark");
        return `switch=${viewSwitchMs.agents}ms, defaults=same-harness, liveProgress=3/25, Antigravity=已镜像 4+restart, Claude=cross-agent->已镜像 6->paused->cleaned->resumed`;
      });

      // Scenario 4a: SessionsView Functional (850 rows, filters, FTS5, Detail Tabs, Duplicate Slugs)
      await runCheck("SessionsView — 850 Rows, Filters, FTS5, Tabs & Duplicate Slugs", async () => {
        viewSwitchMs.sessions = await switchSidebarNav(
          mainPage,
          "会话",
          `Boolean(document.querySelector(".sessions-list-canvas") && document.querySelector(".head-tree-panel") && document.querySelector(".dlp-banner-card"))`,
        );
        assert(
          viewSwitchMs.sessions < BUDGETS.viewSwitchMs,
          `Switch to SessionsView (850 rows) took ${viewSwitchMs.sessions}ms (budget <${BUDGETS.viewSwitchMs}ms)`,
        );

        const fullCanvasHeight = await mainPage.eval<number>(
          `parseFloat(getComputedStyle(document.querySelector(".sessions-list-canvas")).height) || 0`,
        );
        assert(
          fullCanvasHeight >= 850 * 100 - 10,
          `Expected 850-row canvas height >= 84990px, got ${fullCanvasHeight}px`,
        );

        // Device filter: 本机 -> scrollTop === 0 & shrunk count
        await mainPage.eval(`document.querySelector(".sessions-list-pane").scrollTop = 3200`);
        await mainPage.waitFrames(2);
        await clickByText(mainPage, ".sessions-device-filter .seg-btn", "本机");
        await mainPage.waitFrames(2);
        const localFilterState = await mainPage.eval<{ scrollTop: number; canvasHeight: number }>(`(() => ({
          scrollTop: document.querySelector(".sessions-list-pane").scrollTop,
          canvasHeight: parseFloat(getComputedStyle(document.querySelector(".sessions-list-canvas")).height) || 0,
        }))()`);
        assert(localFilterState.scrollTop === 0, `Device filter (本机) did not reset scrollTop to 0: ${localFilterState.scrollTop}`);
        assert(localFilterState.canvasHeight < fullCanvasHeight, "Device filter (本机) did not shrink list");

        // Device filter: 跨设备 -> scrollTop === 0 & remote badges visible
        await mainPage.eval(`document.querySelector(".sessions-list-pane").scrollTop = 2000`);
        await mainPage.waitFrames(2);
        await clickByText(mainPage, ".sessions-device-filter .seg-btn", "跨设备");
        await mainPage.waitFrames(2);
        const remoteFilterState = await mainPage.eval<{ scrollTop: number; canvasHeight: number; hasYskj: boolean }>(`(() => ({
          scrollTop: document.querySelector(".sessions-list-pane").scrollTop,
          canvasHeight: parseFloat(getComputedStyle(document.querySelector(".sessions-list-canvas")).height) || 0,
          hasYskj: (document.querySelector(".sessions-list-pane")?.textContent || "").includes("yskj0849-9927"),
        }))()`);
        assert(remoteFilterState.scrollTop === 0, `Device filter (跨设备) did not reset scrollTop to 0: ${remoteFilterState.scrollTop}`);
        assert(remoteFilterState.canvasHeight < fullCanvasHeight && remoteFilterState.canvasHeight > 0, "Device filter (跨设备) count invalid");
        assert(remoteFilterState.hasYskj, "Remote filter did not display yskj0849-9927 remote session");

        // Restore 全部 -> scrollTop === 0 & full 850 rows restored
        await clickByText(mainPage, ".sessions-device-filter .seg-btn", "全部");
        await mainPage.waitFrames(2);
        const restoredHeight = await mainPage.eval<number>(
          `parseFloat(getComputedStyle(document.querySelector(".sessions-list-canvas")).height) || 0`,
        );
        assert(restoredHeight === fullCanvasHeight, `Restoring 全部 expected height ${fullCanvasHeight}, got ${restoredHeight}`);

        // FTS5 search: scroll down -> search -> snippet band + scrollTop === 0 -> clear cleanly
        await mainPage.eval(`document.querySelector(".sessions-list-pane").scrollTop = 3600`);
        await mainPage.waitFrames(2);
        await mainPage.setInputValue(".sessions-search-wrap input", "FastCDC");
        await mainPage.waitFor(
          `Boolean(document.querySelector(".fts-search-strip")) && (document.querySelector(".fts-search-strip")?.textContent || "").includes("FTS5") && document.querySelectorAll(".session-fts-snippet").length > 0`,
          { timeoutMs: 4_000, label: "FTS5 search strip & snippet band rendered" },
        );
        const ftsScrollTop = await mainPage.eval<number>(`document.querySelector(".sessions-list-pane").scrollTop`);
        assert(ftsScrollTop === 0, `FTS5 search did not reset scrollTop to 0 (got ${ftsScrollTop})`);

        await mainPage.setInputValue(".sessions-search-wrap input", "");
        await mainPage.waitFor(
          `!document.querySelector(".fts-search-strip") && (parseFloat(getComputedStyle(document.querySelector(".sessions-list-canvas")).height) || 0) === ${fullCanvasHeight}`,
          { timeoutMs: 4_000, label: "FTS5 search cleared cleanly" },
        );

        // Detail tabs: .head-tree-panel & .dlp-banner-card NEVER collapse vertically on ANY tab
        await mainPage.eval(`document.querySelector(".session-row")?.click()`);
        await mainPage.waitFor(`Boolean(document.querySelector(".head-tree-panel") && document.querySelector(".dlp-banner-card"))`, {
          label: "Session #0 head-tree-panel & dlp-banner-card visible",
        });
        // Verify collapsed .dlp-banner-card has zero flex-shrink collapse, then expand to verify full height >= 40px across all 3 tabs
        const collapsedDlp = await mainPage.eval<{ h: number; scrollH: number; clientH: number; flexShrink: string }>(`(() => {
          const el = document.querySelector(".dlp-banner-card");
          return { h: el.getBoundingClientRect().height, scrollH: el.scrollHeight, clientH: el.clientHeight, flexShrink: getComputedStyle(el).flexShrink };
        })()`);
        assert(
          collapsedDlp.h >= 32 && collapsedDlp.scrollH <= collapsedDlp.clientH + 1 && collapsedDlp.flexShrink === "0",
          `Collapsed .dlp-banner-card vertical collapse detected: ${JSON.stringify(collapsedDlp)}`,
        );
        await mainPage.eval(`document.querySelector(".dlp-banner-toggle")?.click()`);
        await mainPage.waitFor(`Boolean(document.querySelector(".dlp-audit-list"))`, {
          label: "DLP audit banner expanded",
        });
        // Verify default tab is 对话与产物, hero CTA jumps to 3-card Restore, and all 3 tabs preserve panel heights
        const initialActiveTab = await mainPage.eval<string>(
          `(document.querySelector('.sp-detail-tabs .sp-detail-tab[aria-selected="true"]')?.textContent || "").trim()`,
        );
        assert(
          initialActiveTab === "对话与产物",
          `SessionsView default active tab must be "对话与产物", got "${initialActiveTab}"`,
        );
        for (const tabLabel of ["对话与产物", "还原到本地", "同步记录"]) {
          await clickByText(mainPage, ".sp-detail-tabs .sp-detail-tab", tabLabel);
          await mainPage.waitFrames(2);
          if (tabLabel === "还原到本地") {
            const restoreCardCount = await mainPage.eval<number>(
              `document.querySelectorAll(".sp-restore-mode-grid .sp-restore-card").length`,
            );
            assert(restoreCardCount === 3, `Expected 3 visual restore mode cards, got ${restoreCardCount}`);
            await clickByText(mainPage, ".sp-restore-card", "跨工具接力");
            await mainPage.waitFor(`document.querySelectorAll(".sp-target-chip").length >= 3`, {
              label: "Cross-agent target chips rendered",
            });
          }
          const panelStats = await mainPage.eval<{
            headTreeH: number;
            headTreeClip: boolean;
            dlpBannerH: number;
            dlpBannerClip: boolean;
          }>(`(() => {
            const ht = document.querySelector(".head-tree-panel");
            const dlp = document.querySelector(".dlp-banner-card");
            return {
              headTreeH: ht?.getBoundingClientRect().height || 0,
              headTreeClip: Boolean(ht && ht.scrollHeight > ht.clientHeight + 2),
              dlpBannerH: dlp?.getBoundingClientRect().height || 0,
              dlpBannerClip: Boolean(dlp && dlp.scrollHeight > dlp.clientHeight + 2),
            };
          })()`);
          assert(
            panelStats.headTreeH >= BUDGETS.minDetailPanelHeightPx && !panelStats.headTreeClip,
            `Detail tab "${tabLabel}": .head-tree-panel collapsed/clipped (${JSON.stringify(panelStats)})`,
          );
          assert(
            panelStats.dlpBannerH >= BUDGETS.minDetailPanelHeightPx && !panelStats.dlpBannerClip,
            `Detail tab "${tabLabel}": .dlp-banner-card collapsed/clipped (${JSON.stringify(panelStats)})`,
          );
        }
        await mainPage.eval(`document.querySelector(".dlp-banner-toggle")?.click()`);
        await clickByText(mainPage, ".sp-detail-tabs .sp-detail-tab", "对话与产物");

        // Duplicate-slug selection: scroll to duplicate group #5 (indices 155, 156, 157), click 2nd & 3rd duplicate rows
        const dupTarget = await mainPage.eval<{
          slug: string;
          baseIndex: number;
          copy2Title: string;
          copy3Title: string;
          rowPitch: number;
        }>(`(() => {
          const g = window.__HUMA_E2E__.duplicateGroups[4];
          const item = document.querySelector(".sessions-list-item");
          const h = item ? item.getBoundingClientRect().height : 118;
          return {
            slug: g.slug,
            baseIndex: g.entries[0].index,
            copy2Title: g.entries[1].title,
            copy3Title: g.entries[2].title,
            rowPitch: Math.round(h) + 4,
          };
        })()`);

        await mainPage.eval(`(() => {
          const pane = document.querySelector(".sessions-list-pane");
          pane.scrollTop = Math.max(0, (${dupTarget.baseIndex} - 1) * ${dupTarget.rowPitch});
        })()`);
        await mainPage.waitFor(
          `Array.from(document.querySelectorAll(".session-row")).some((r) => (r.textContent || "").includes(${JSON.stringify(dupTarget.copy2Title)})) && Array.from(document.querySelectorAll(".session-row")).some((r) => (r.textContent || "").includes(${JSON.stringify(dupTarget.copy3Title)}))`,
          { label: "Duplicate group #5 rows mounted in virtualized viewport" },
        );

        for (const expectedTitle of [dupTarget.copy2Title, dupTarget.copy3Title]) {
          await clickByText(mainPage, ".session-row", expectedTitle);
          await mainPage.waitFor(
            `(document.querySelector(".session-detail-pane h2")?.textContent || "").trim() === ${JSON.stringify(expectedTitle)}`,
            { label: `Detail pane matches clicked duplicate "${expectedTitle}"` },
          );
          await mainPage.waitFrames(2);
          const selectedCount = await mainPage.eval<number>(`document.querySelectorAll(".session-row.selected").length`);
          assert(
            selectedCount === 1,
            `Duplicate-slug selection bug: expected selectedCount === 1 for "${expectedTitle}", got ${selectedCount}`,
          );
        }

        // Scroll back to top (exposing yskj0849-9927 pill) & audit layout at 1200x820 and narrow 880x820
        await mainPage.eval(`document.querySelector(".sessions-list-pane").scrollTop = 0`);
        await mainPage.waitFrames(2);
        await mainPage.eval(`document.querySelector(".session-row")?.click()`);
        await mainPage.waitFrames(2);
        assertLayoutClean(await auditLayout(mainPage), "SessionsView/dark/1200x820");

        await mainPage.setViewport({ width: 880, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(3);
        assertLayoutClean(await auditLayout(mainPage), "SessionsView/dark/880x820");
        const narrowHeights = await mainPage.eval<{ headTreeH: number; dlpBannerH: number; dlpClip: boolean }>(`(() => {
          const dlp = document.querySelector(".dlp-banner-card");
          return {
            headTreeH: document.querySelector(".head-tree-panel")?.getBoundingClientRect().height || 0,
            dlpBannerH: dlp?.getBoundingClientRect().height || 0,
            dlpClip: Boolean(dlp && dlp.scrollHeight > dlp.clientHeight + 2),
          };
        })()`);
        assert(
          narrowHeights.headTreeH >= BUDGETS.minDetailPanelHeightPx && narrowHeights.dlpBannerH >= 32 && !narrowHeights.dlpClip,
          `SessionsView narrow 880x820 panel collapse: ${JSON.stringify(narrowHeights)}`,
        );
        await mainPage.setViewport({ width: 1200, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(2);

        return `switch=${viewSwitchMs.sessions}ms, 850 rows, filters+FTS5+3 tabs+dup-slug (${dupTarget.slug}) OK`;
      });

      // Scenario 4b: 850-Row Free-Spin Wheel Stress Gate (Performance & Scroll Regression)
      await runCheck("Perf Gate — 850-Row Free-Spin Wheel Stress", async () => {
        wheelStress = await runWheelStressGate(mainPage);
        assert(
          wheelStress.maxScrollTopReached > 3000,
          `Wheel stress did not actually scroll the list (maxScrollTop=${wheelStress.maxScrollTopReached})`,
        );
        assert(
          wheelStress.scrollHeightDelta === 0,
          `scrollHeight drifted by ${wheelStress.scrollHeightDelta}px during 850-row scroll (expected 0)`,
        );
        assert(
          wheelStress.postWheelRunawayEvents === 0,
          `Detected ${wheelStress.postWheelRunawayEvents} post-wheel scroll runaway/bounceback event(s) during 1000ms watch`,
        );
        assert(
          wheelStress.blankFrames === 0 && wheelStress.minVisibleRows >= BUDGETS.minVisibleRows,
          `Blank frames detected during wheel stress: blankFrames=${wheelStress.blankFrames}, minVisibleRows=${wheelStress.minVisibleRows}`,
        );
        assert(
          wheelStress.maxDomItems <= BUDGETS.maxDomItems,
          `Virtualizer DOM grew unbounded: maxDomItems=${wheelStress.maxDomItems} (limit <=${BUDGETS.maxDomItems})`,
        );
        assert(
          wheelStress.detailMutationsDuringScroll === 0,
          `Detail pane re-rendered during list scroll: detailMutationsDuringScroll=${wheelStress.detailMutationsDuringScroll}`,
        );
        assert(
          wheelStress.rowBackdropFilterCount === 0,
          `Found ${wheelStress.rowBackdropFilterCount} row(s) with forbidden backdrop-filter`,
        );
        assert(
          wheelStress.rafP95Ms < BUDGETS.rafP95Ms,
          `rAF frame p95 ${wheelStress.rafP95Ms}ms exceeded budget <${BUDGETS.rafP95Ms}ms (p50=${wheelStress.rafP50Ms}ms, max=${wheelStress.rafMaxMs}ms)`,
        );

        return `p95=${wheelStress.rafP95Ms}ms, maxDom=${wheelStress.maxDomItems}, minVis=${wheelStress.minVisibleRows}, drift=0px, runaway=0, detailMut=0`;
      });

      // Scenario 5: HistoryView via 存储与版本 › 版本时间轴 (1200x820 Dark)
      await runCheck("Storage & History — 版本时间轴 DAG, Inspector & Hollow Merge Dots", async () => {
        await switchSidebarNav(
          mainPage,
          "存储与版本",
          `Boolean(document.querySelector("#storage-tab-history") && document.querySelectorAll(".remote-entry").length >= 2)`,
        );
        const tHist = performance.now();
        await mainPage.eval(`document.querySelector("#storage-tab-history").click()`);
        await mainPage.waitFor(
          `document.querySelectorAll(".commit-row").length >= 5 && Boolean(document.querySelector(".commit-inspector"))`,
          { timeoutMs: 5_000, label: "HistoryView sub-tab mounted" },
        );
        await mainPage.waitFrames(2);
        viewSwitchMs.history = Math.round((performance.now() - tHist) * 10) / 10;
        assert(
          viewSwitchMs.history < BUDGETS.viewSwitchMs,
          `Switch to HistoryView sub-tab took ${viewSwitchMs.history}ms (budget <${BUDGETS.viewSwitchMs}ms)`,
        );

        // Verify embedded HistoryView does not render a duplicate h1
        const h1Count = await mainPage.eval<number>(`document.querySelectorAll("h1").length`);
        assert(h1Count === 1, `Expected single h1 inside 存储与版本 › 版本时间轴, got ${h1Count}`);

        // Click 2nd commit row and assert inspector updates
        const secondCommit = await mainPage.eval<{ sha: string; subject: string }>(`(() => {
          const rows = document.querySelectorAll(".commit-row");
          const row = rows[1];
          const sha = (row.querySelector(".mono")?.textContent || "").trim();
          const subject = (row.querySelector("span.truncate")?.textContent || "").trim();
          row.click();
          return { sha, subject };
        })()`);
        await mainPage.waitFor(
          `(document.querySelector(".commit-inspector")?.textContent || "").includes(${JSON.stringify(secondCommit.sha)})`,
          { label: `History inspector updated to ${secondCommit.sha}` },
        );

        const hollowDotsCount = await verifyHistoryHollowMergeDots(mainPage, "HistoryView/dark");
        assertLayoutClean(await auditLayout(mainPage), "HistoryView/dark");
        return `switch=${viewSwitchMs.history}ms, clicked ${secondCommit.sha}, ${hollowDotsCount} opaque hollow merge dots`;
      });

      // Scenario 6: RemotesView via 存储与版本 › 云端上游 (1200x820 + narrow 880x820, Dark)
      await runCheck("Storage & History — 云端上游 7 Providers, Zero Mode B & Inline Edit", async () => {
        const tRem = performance.now();
        await mainPage.eval(`document.querySelector("#storage-tab-remotes").click()`);
        await mainPage.waitFor(`document.querySelectorAll(".remote-entry").length >= 2`, {
          timeoutMs: 5_000,
          label: "RemotesView sub-tab mounted",
        });
        await mainPage.waitFrames(2);
        viewSwitchMs.remotes = Math.round((performance.now() - tRem) * 10) / 10;
        assert(
          viewSwitchMs.remotes < BUDGETS.viewSwitchMs,
          `Switch to RemotesView sub-tab took ${viewSwitchMs.remotes}ms (budget <${BUDGETS.viewSwitchMs}ms)`,
        );

        // Verify embedded RemotesView omits duplicate h1 & hosts + 挂载新上游 in header
        const h1Count = await mainPage.eval<number>(`document.querySelectorAll("h1").length`);
        assert(h1Count === 1, `Expected single h1 inside 存储与版本 › 云端上游, got ${h1Count}`);

        // Open + 挂载新上游 wizard -> assert EXACTLY 7 personal providers & 0 Mode B/enterprise terms
        await clickByText(mainPage, ".storage-shell-head button", "挂载新上游");
        await mainPage.waitFor(`Boolean(document.querySelector(".provider-card-grid"))`, {
          label: "Add Remote wizard opened",
        });
        const wizardAudit = await mainPage.eval<{
          providerCount: number;
          providerNames: string[];
          forbiddenMatches: string[];
        }>(`(() => {
          const cards = Array.from(document.querySelectorAll(".provider-card-grid .provider-card"));
          const names = cards.map((c) => (c.querySelector(".provider-card-name")?.textContent || "").trim());
          const fullText = (document.body.innerText || "") + "\\n" + (document.documentElement.innerHTML || "");
          const forbiddenTerms = ["huma-server", "企业服务端", "Mode B", "Enterprise KMS"];
          const matches = forbiddenTerms.filter((term) => new RegExp(term.replace(/[.*+?^$\{\}()|[\\]\\\\]/g, "\\\\$&"), "i").test(fullText));
          return { providerCount: cards.length, providerNames: names, forbiddenMatches: matches };
        })()`);

        assert(
          wizardAudit.providerCount === 7,
          `Expected EXACTLY 7 personal providers in Remotes wizard, got ${wizardAudit.providerCount}: ${JSON.stringify(wizardAudit.providerNames)}`,
        );
        assert(
          wizardAudit.forbiddenMatches.length === 0,
          `Enterprise / Mode B leftovers detected in DOM: ${JSON.stringify(wizardAudit.forbiddenMatches)}`,
        );

        // Click 编辑 on existing remote `origin` -> inline .remote-edit-drawer inside that card, NOT top form
        const clickedOriginEdit = await mainPage.eval<boolean>(`(() => {
          const entries = Array.from(document.querySelectorAll(".remote-entry"));
          const origin = entries.find((e) => (e.querySelector(".remote-entry-head")?.textContent || "").includes("origin"));
          if (!origin) return false;
          const editBtn = Array.from(origin.querySelectorAll("button")).find((b) => (b.textContent || "").trim() === "编辑");
          if (!editBtn) return false;
          editBtn.click();
          return true;
        })()`);
        assert(clickedOriginEdit, 'Failed to click "编辑" button on existing remote "origin"');
        await mainPage.waitFor(`Boolean(document.querySelector(".remote-edit-drawer"))`, {
          label: "Inline .remote-edit-drawer opened inside origin card",
        });

        const editAudit = await mainPage.eval<{
          inlineInsideOrigin: boolean;
          totalEditDrawers: number;
          topWizardForms: number;
        }>(`(() => {
          const entries = Array.from(document.querySelectorAll(".remote-entry"));
          const origin = entries.find((e) => (e.querySelector(".remote-entry-head")?.textContent || "").includes("origin"));
          return {
            inlineInsideOrigin: Boolean(origin && origin.querySelector(".remote-edit-drawer")),
            totalEditDrawers: document.querySelectorAll(".remote-edit-drawer").length,
            topWizardForms: document.querySelectorAll(".provider-card-grid").length,
          };
        })()`);
        assert(
          editAudit.inlineInsideOrigin && editAudit.totalEditDrawers === 1 && editAudit.topWizardForms === 0,
          `Inline remote edit invariant violated: ${JSON.stringify(editAudit)}`,
        );

        // Verify Spotify ••• overflow menu + P0 Confirmation Modal safety guard on destructive actions
        await mainPage.eval(`document.querySelector('button[aria-label="origin 更多操作"]').click()`);
        await mainPage.waitFor(`Boolean(document.querySelector(".sp-overflow-menu"))`, {
          label: "RemotesView ••• overflow menu open",
        });
        await clickByText(mainPage, ".sp-overflow-menu .sp-overflow-item", "移除上游");
        await mainPage.waitFor(`Boolean(document.querySelector(".sp-confirm-modal"))`, {
          label: "RemotesView P0 destructive confirmation modal open",
        });
        const confirmModalCheck = await mainPage.eval<{ title: string; removeCalled: boolean }>(`(() => ({
          title: (document.querySelector("#remote-confirm-title")?.textContent || "").trim(),
          removeCalled: window.__HUMA_E2E__.ipcCalls.some((c) => c.cmd === "remove_remote"),
        }))()`);
        assert(
          confirmModalCheck.title.includes("origin") && !confirmModalCheck.removeCalled,
          `RemotesView confirmation modal guard failed: ${JSON.stringify(confirmModalCheck)}`,
        );
        // Cancel modal cleanly without deleting remote
        await clickByText(mainPage, ".sp-confirm-modal button", "取消", { exact: true });
        await mainPage.waitFor(`!document.querySelector(".sp-confirm-modal")`, {
          label: "RemotesView confirmation modal dismissed",
        });

        assertLayoutClean(await auditLayout(mainPage), "RemotesView/dark/1200x820");

        // Narrow 880x820: 0 pill/button overlaps inside .remote-entry-head & 0 overflow
        await mainPage.setViewport({ width: 880, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(3);
        await verifyRemoteEntryHeadZeroOverlaps(mainPage, "RemotesView/dark/880x820");
        assertLayoutClean(await auditLayout(mainPage), "RemotesView/dark/880x820");

        await mainPage.setViewport({ width: 1200, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(2);
        return `switch=${viewSwitchMs.remotes}ms, 7 personal providers, 0 Mode B refs, inline drawer OK, 0 overlaps@880px`;
      });

      // Scenario 6b: TailscaleView via 存储与版本 › Tailscale 组网 (1200x820 + narrow 880x820, Dark)
      await runCheck("Storage & History — Tailscale Mesh Join, Peer Discovery, Sync & Logout Guard", async () => {
        const tTs = performance.now();
        await mainPage.eval(`document.querySelector("#storage-tab-tailscale").click()`);
        await mainPage.waitFor(`Boolean(document.querySelector(".ts-mesh-view"))`, {
          timeoutMs: 5_000,
          label: "TailscaleView sub-tab mounted",
        });
        await mainPage.waitFrames(2);
        const tsSwitchMs = Math.round((performance.now() - tTs) * 10) / 10;
        assert(
          tsSwitchMs < BUDGETS.viewSwitchMs,
          `Switch to TailscaleView took ${tsSwitchMs}ms (budget <${BUDGETS.viewSwitchMs}ms)`,
        );

        // Expand advanced Headscale options disclosure
        await clickByText(mainPage, ".ts-mesh-view .ts-advanced-trigger", "高级选项");
        await mainPage.waitFor(`Boolean(document.querySelector(".ts-advanced-panel"))`, {
          label: "Tailscale advanced Headscale options expanded",
        });
        assertLayoutClean(await auditLayout(mainPage), "TailscaleView/disconnected/1200x820");

        // One-click join Tailscale mesh -> Running + auto-discovered Huma peer
        await clickByText(mainPage, ".ts-mesh-view .ts-join-cta", "一键加入 Tailscale 组网");
        await mainPage.waitFor(
          `Boolean(document.querySelector(".ts-self-card")) && document.querySelectorAll(".ts-peer-row").length >= 1`,
          { label: "Tailscale connected & discovered Huma peer" },
        );
        await mainPage.waitFrames(2);

        const connectedAudit = await mainPage.eval<{
          hasSelfIp: boolean;
          hasMacStudio: boolean;
          hasDirectBadge: boolean;
          switchCount: number;
        }>(`(() => {
          const text = document.querySelector(".ts-mesh-view")?.innerText || "";
          return {
            hasSelfIp: text.includes("100.64.0.10"),
            hasMacStudio: text.includes("Mac Studio (Home)"),
            hasDirectBadge: text.includes("直连 P2P"),
            switchCount: document.querySelectorAll('.ts-mesh-view button[role="switch"]').length,
          };
        })()`);
        assert(
          connectedAudit.hasSelfIp && connectedAudit.hasMacStudio && connectedAudit.hasDirectBadge && connectedAudit.switchCount === 3,
          `Tailscale connected view audit failed: ${JSON.stringify(connectedAudit)}`,
        );

        // Sync discovered Huma peer & verify lastSyncedAt updates
        await clickByText(mainPage, ".ts-peer-row button", "立即同步");
        await mainPage.waitFor(
          `(document.querySelector(".ts-peer-row")?.innerText || "").includes("上次同步")`,
          { label: "Tailscale peer sync updated lastSyncedAt" },
        );

        // Toggle policy switch cleanly
        const switchBefore = await mainPage.eval<string>(
          `document.querySelector('.ts-mesh-view button[role="switch"]')?.getAttribute("aria-checked") || ""`,
        );
        await mainPage.eval(`document.querySelector('.ts-mesh-view button[role="switch"]')?.click()`);
        await mainPage.waitFrames(3);
        const switchAfter = await mainPage.eval<string>(
          `document.querySelector('.ts-mesh-view button[role="switch"]')?.getAttribute("aria-checked") || ""`,
        );
        assert(
          switchBefore !== switchAfter,
          `Tailscale policy switch did not toggle: before=${switchBefore} after=${switchAfter}`,
        );

        // Layout audit at 1200x820 and narrow 880x820
        assertLayoutClean(await auditLayout(mainPage), "TailscaleView/connected/1200x820");
        await mainPage.setViewport({ width: 880, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(3);
        assertLayoutClean(await auditLayout(mainPage), "TailscaleView/connected/880x820");
        await mainPage.setViewport({ width: 1200, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(2);

        // Overflow menu -> P0 confirmation modal on Logout -> returns cleanly to disconnected hero
        await mainPage.eval(`document.querySelector('.ts-self-card .sp-overflow-trigger')?.click()`);
        await mainPage.waitFor(`Boolean(document.querySelector(".ts-self-card .sp-overflow-menu"))`, {
          label: "Tailscale overflow menu open",
        });
        await clickByText(mainPage, ".ts-self-card .sp-overflow-item", "退出登录");
        await mainPage.waitFor(`Boolean(document.querySelector(".sp-confirm-modal"))`, {
          label: "Tailscale P0 logout confirmation modal open",
        });
        await clickByText(mainPage, ".sp-confirm-modal button", "退出并清除");
        await mainPage.waitFor(`Boolean(document.querySelector(".ts-hero-card"))`, {
          label: "Returned to disconnected Tailscale hero after logout",
        });

        return `switch=${tsSwitchMs}ms, one-click join, peer sync, policy switch, P0 logout guard, clean@1200px+880px`;
      });

      // Scenario 7: SettingsView (1200x820 Dark <-> Light toggle + Daemon Log tab)
      await runCheck("SettingsView — General, Daemon Log & Theme Toggle", async () => {
        viewSwitchMs.settings = await switchSidebarNav(
          mainPage,
          "设置",
          `(document.querySelector(".page-title")?.textContent || "").trim() === "设置"`,
        );
        assert(
          viewSwitchMs.settings < BUDGETS.viewSwitchMs,
          `Switch to SettingsView took ${viewSwitchMs.settings}ms (budget <${BUDGETS.viewSwitchMs}ms)`,
        );

        // Switch to Daemon Log tab (`同步与后台`)
        await clickByText(mainPage, ".page-header .segmented .seg-btn", "同步与后台");
        await mainPage.waitFor(
          `(document.body.innerText || "").includes("SyncService") && window.__HUMA_E2E__.ipcCalls.some((c) => c.cmd === "get_daemon_logs")`,
          { label: "Daemon logs loaded in Settings -> 同步与后台" },
        );

        // Switch back to General tab (`常规`) & toggle Light <-> Dark
        await clickByText(mainPage, ".page-header .segmented .seg-btn", "常规", { exact: true });
        await mainPage.waitFor(`(document.body.innerText || "").includes("外观主题")`, {
          label: "Settings General tab visible",
        });

        await clickByText(mainPage, ".list .segmented .seg-btn", "浅色", { exact: true });
        await mainPage.waitFrames(2);
        const lightTheme = await mainPage.eval<string>(`document.documentElement.dataset.theme || ""`);
        assert(lightTheme === "light", `Expected data-theme="light", got "${lightTheme}"`);

        await clickByText(mainPage, ".list .segmented .seg-btn", "深色", { exact: true });
        await mainPage.waitFrames(2);
        const darkTheme = await mainPage.eval<string>(`document.documentElement.dataset.theme || ""`);
        assert(darkTheme === "dark", `Expected data-theme="dark", got "${darkTheme}"`);

        assertLayoutClean(await auditLayout(mainPage), "SettingsView/dark");
        return `switch=${viewSwitchMs.settings}ms, Daemon Log loaded, Light<->Dark toggle verified`;
      });

      // Scenario 7b: Main window `nav:navigate` openUpdateModal handoff from bar
      await runCheck("Bar -> Main Window Update Modal Navigation", async () => {
        // Start from Overview and push available update state
        await switchSidebarNav(mainPage, "总览", `Boolean(document.querySelector(".ov-pulse-card"))`);
        await mainPage.eval(
          `window.__HUMA_E2E__.setUpdateState(${JSON.stringify(E2E_AVAILABLE_UPDATE_STATE)})`,
        );
        await mainPage.waitFrames(2);

        // 1. Canonical payload emitted by popover .pop-update-pill / tray.rs
        await mainPage.eval(
          `window.__HUMA_E2E__.emitEvent("nav:navigate", { view: "settings", tab: "updates", openUpdateModal: true })`,
        );
        await mainPage.waitFor(
          `(document.querySelector(".page-title")?.textContent || "").trim() === "设置" && Boolean(document.querySelector(".update-modal"))`,
          { timeoutMs: 4_000, label: "Settings + .update-modal opened via nav:navigate" },
        );
        const modalInfo = await mainPage.eval<{
          width: number;
          height: number;
          heading: string;
          activeSettingsTab: string;
        }>(`(() => {
          const m = document.querySelector(".update-modal");
          const r = m.getBoundingClientRect();
          const activeSeg = document.querySelector(".page-header .segmented .seg-btn.active");
          return {
            width: r.width,
            height: r.height,
            heading: (document.querySelector("#huma-update-modal-title")?.textContent || "").trim(),
            activeSettingsTab: (activeSeg?.textContent || "").trim(),
          };
        })()`);
        assert(
          modalInfo.width > 200 && modalInfo.height > 150 && modalInfo.heading.includes("2.3.2"),
          `UpdateModal not visibly rendered with v2.3.2: ${JSON.stringify(modalInfo)}`,
        );
        assert(
          modalInfo.activeSettingsTab.includes("更新"),
          `Expected active Settings tab "更新与关于", got "${modalInfo.activeSettingsTab}"`,
        );
        assertLayoutClean(await auditLayout(mainPage), "UpdateModal/dark");

        // Close modal and return to Settings -> General so subsequent Light sweep keeps same start tab
        await mainPage.eval(`document.querySelector('.update-modal button[aria-label="Close"]')?.click()`);
        await mainPage.waitFor(`!document.querySelector(".update-modal")`, {
          timeoutMs: 3_000,
          label: "UpdateModal closed",
        });

        // 2. Shorthand `{ tab: "settings", openUpdateModal: true }` compatibility
        await switchSidebarNav(mainPage, "总览", `Boolean(document.querySelector(".ov-pulse-card"))`);
        await mainPage.eval(
          `window.__HUMA_E2E__.emitEvent("nav:navigate", { tab: "settings", openUpdateModal: true })`,
        );
        await mainPage.waitFor(
          `(document.querySelector(".page-title")?.textContent || "").trim() === "设置" && Boolean(document.querySelector(".update-modal"))`,
          { timeoutMs: 4_000, label: "Settings + .update-modal opened via shorthand nav:navigate" },
        );
        await mainPage.eval(`document.querySelector('.update-modal button[aria-label="Close"]')?.click()`);
        await mainPage.waitFor(`!document.querySelector(".update-modal")`, {
          timeoutMs: 3_000,
          label: "UpdateModal closed after shorthand check",
        });

        // Restore upToDate state & Settings -> General tab for Light sweep
        await mainPage.eval(
          `window.__HUMA_E2E__.setUpdateState({ phase: "upToDate", currentVersion: "2.3.0", latestVersion: "2.3.0", canSelfUpdate: true })`,
        );
        await clickByText(mainPage, ".page-header .segmented .seg-btn", "常规", { exact: true });
        await mainPage.waitFor(`(document.body.innerText || "").includes("外观主题")`, {
          label: "Restored Settings General tab before Light sweep",
        });

        return `modal="${modalInfo.heading}" (${Math.round(modalInfo.width)}×${Math.round(modalInfo.height)}), tab="${modalInfo.activeSettingsTab}", shorthand OK`;
      });

      // Light Theme Cross-View Visual & Layout Integrity Gate (1200x820 + 880x820)
      await runCheck("Light Theme — All Views & Storage Sub-Tabs Layout & Narrow Integrity Sweep", async () => {
        await clickByText(mainPage, ".list .segmented .seg-btn", "浅色", { exact: true });
        await mainPage.setColorScheme("light");
        await mainPage.waitFrames(3);
        assert(
          (await mainPage.eval<string>(`document.documentElement.dataset.theme`)) === "light",
          "Failed to enter light theme for cross-view sweep",
        );

        // Settings Light
        assertLayoutClean(await auditLayout(mainPage), "SettingsView/light/1200x820");

        // Overview Light (1200x820 + 880x820 narrow check + monochrome obsidian primary CTA)
        const ovMs = await switchSidebarNav(mainPage, "总览", `Boolean(document.querySelector(".ov-pulse-card"))`);
        assert(ovMs < BUDGETS.viewSwitchMs, `Light Overview switch ${ovMs}ms > ${BUDGETS.viewSwitchMs}ms`);
        const lightCtaBg = await mainPage.eval<string>(
          `getComputedStyle(document.querySelector(".ov-sync-primary-btn")).backgroundColor`,
        );
        assert(
          lightCtaBg === "rgb(17, 18, 20)",
          `Overview light primary CTA must be monochrome obsidian rgb(17, 18, 20), got ${lightCtaBg}`,
        );
        assertLayoutClean(await auditLayout(mainPage), "OverviewView/light/1200x820");
        await mainPage.setViewport({ width: 880, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(2);
        assertLayoutClean(await auditLayout(mainPage), "OverviewView/light/880x820");
        await mainPage.setViewport({ width: 1200, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(2);

        // Agents Light (1200x820 + 880x820 with Antigravity 立即镜像 & 清理镜像 visible)
        const agMs = await switchSidebarNav(mainPage, "Agent", `document.querySelectorAll(".agent-connect-row.connected").length >= 10`);
        assert(agMs < BUDGETS.viewSwitchMs, `Light Agents switch ${agMs}ms > ${BUDGETS.viewSwitchMs}ms`);
        assertLayoutClean(await auditLayout(mainPage), "AgentsView/light/1200x820");
        await mainPage.setViewport({ width: 880, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(2);
        assertLayoutClean(await auditLayout(mainPage), "AgentsView/light/880x820");
        await mainPage.setViewport({ width: 1200, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(2);

        // Sessions Light (1200x820 + 880x820)
        const seMs = await switchSidebarNav(mainPage, "会话", `Boolean(document.querySelector(".sessions-list-canvas"))`);
        assert(seMs < BUDGETS.viewSwitchMs, `Light Sessions switch ${seMs}ms > ${BUDGETS.viewSwitchMs}ms`);
        assertLayoutClean(await auditLayout(mainPage), "SessionsView/light/1200x820");
        await mainPage.setViewport({ width: 880, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(3);
        assertLayoutClean(await auditLayout(mainPage), "SessionsView/light/880x820");
        await mainPage.setViewport({ width: 1200, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(2);

        // Storage & History Light -> Remotes sub-tab (1200x820 + 880x820 zero overlaps) + History sub-tab (opaque hollow merge dots)
        const reMs = await switchSidebarNav(mainPage, "存储与版本", `document.querySelectorAll(".remote-entry").length >= 2`);
        assert(reMs < BUDGETS.viewSwitchMs, `Light Storage/Remotes switch ${reMs}ms > ${BUDGETS.viewSwitchMs}ms`);
        assertLayoutClean(await auditLayout(mainPage), "RemotesView/light/1200x820");
        await mainPage.setViewport({ width: 880, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(3);
        await verifyRemoteEntryHeadZeroOverlaps(mainPage, "RemotesView/light/880x820");
        assertLayoutClean(await auditLayout(mainPage), "RemotesView/light/880x820");
        await mainPage.setViewport({ width: 1200, height: 820, deviceScaleFactor: 1 });
        await mainPage.waitFrames(2);

        const tHiLight = performance.now();
        await mainPage.eval(`document.querySelector("#storage-tab-history").click()`);
        await mainPage.waitFor(`document.querySelectorAll(".commit-row").length >= 5`, {
          timeoutMs: 5_000,
          label: "Light History sub-tab mounted",
        });
        await mainPage.waitFrames(2);
        const hiMs = Math.round((performance.now() - tHiLight) * 10) / 10;
        assert(hiMs < BUDGETS.viewSwitchMs, `Light History sub-tab switch ${hiMs}ms > ${BUDGETS.viewSwitchMs}ms`);
        await verifyHistoryHollowMergeDots(mainPage, "HistoryView/light");
        assertLayoutClean(await auditLayout(mainPage), "HistoryView/light/1200x820");

        return `6/6 views clean @1200px & @880px (max light switch=${Math.max(ovMs, agMs, seMs, hiMs, reMs)}ms)`;
      });

      // Zero runtime console/page errors across entire main app session
      await runCheck("Zero Console & Uncaught Page Errors", async () => {
        allConsoleErrors.push(...mainPage.consoleErrors);
        allPageErrors.push(...mainPage.pageErrors);
        assert(
          allConsoleErrors.length === 0,
          `Console errors observed (${allConsoleErrors.length}): ${allConsoleErrors.join(" | ")}`,
        );
        assert(
          allPageErrors.length === 0,
          `Uncaught page errors observed (${allPageErrors.length}): ${allPageErrors.join(" | ")}`,
        );
        return "consoleErrors=0, pageErrors=0";
      });
    } finally {
      await mainPage.close();
    }
  } finally {
    if (chrome) {
      await chrome.close();
    }
    server.stop();
  }

  const totalDurationMs = Math.round((performance.now() - suiteStart) * 10) / 10;
  const ok = checks.every((c) => c.passed);

  return {
    ok,
    totalDurationMs,
    checks,
    metrics: {
      bootMs,
      viewSwitchMs,
      wheelStress,
      consoleErrors: allConsoleErrors,
      pageErrors: allPageErrors,
    },
  };
}

if (import.meta.main) {
  const args = new Set(process.argv.slice(2));
  const skipBuild = args.has("--skip-build");
  const jsonOutput = args.has("--json");

  try {
    const report = await runDesktopE2E({ skipBuild });
    if (jsonOutput) {
      console.log(JSON.stringify(report, null, 2));
    } else {
      console.log("\n=== Huma Desktop UI E2E (Headless Chrome CDP) ===");
      for (const check of report.checks) {
        const icon = check.passed ? "PASS" : "FAIL";
        const suffix = check.passed
          ? check.detail
            ? ` — ${check.detail}`
            : ""
          : ` — ${check.error}`;
        console.log(`[${icon}] ${check.name} (${check.durationMs}ms)${suffix}`);
      }
      console.log(
        `\nSummary: ${report.checks.filter((c) => c.passed).length}/${report.checks.length} passed in ${report.totalDurationMs}ms`,
      );
    }
    process.exit(report.ok ? 0 : 1);
  } catch (err) {
    const message = err instanceof Error ? err.stack || err.message : String(err);
    if (jsonOutput) {
      console.log(JSON.stringify({ ok: false, error: message }, null, 2));
    } else {
      console.error(`\n[FATAL] Desktop UI E2E failed:\n${message}`);
    }
    process.exit(1);
  }
}
