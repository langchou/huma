import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
  buildConcaveShellPaths,
  buildHeatmapGrid,
  buildRecentBars,
  computeHeatmapLevel,
  formatCompactCount,
} from "../activity.ts";
import { getTranslations, TRANSLATIONS } from "../i18n.ts";
import { __resetDemoStateForTests, humaApi } from "../ipc.ts";
import type { ActivityHeatmapDay } from "../types.ts";

function utcDateStr(year: number, month1: number, day: number): string {
  const dt = new Date(Date.UTC(year, month1 - 1, day));
  const y = dt.getUTCFullYear();
  const m = String(dt.getUTCMonth() + 1).padStart(2, "0");
  const d = String(dt.getUTCDate()).padStart(2, "0");
  return `${y}-${m}-${d}`;
}

function makeLinearDays(endY: number, endM: number, endD: number, count: number): ActivityHeatmapDay[] {
  const endMs = Date.UTC(endY, endM - 1, endD);
  const out: ActivityHeatmapDay[] = [];
  for (let offset = count - 1; offset >= 0; offset -= 1) {
    const dt = new Date(endMs - offset * 86_400_000);
    const idx = count - 1 - offset;
    const turns = idx % 7 === 6 ? 0 : (idx % 12) * 35 + 10;
    const sessions = turns > 0 ? Math.max(1, Math.round(turns / 28)) : 0;
    out.push({
      date: utcDateStr(dt.getUTCFullYear(), dt.getUTCMonth() + 1, dt.getUTCDate()),
      sessions,
      turns,
      bytes: turns * 4096,
    });
  }
  return out;
}

describe("formatCompactCount", () => {
  test("formats integers, K, M, B compactly with clean decimal trimming", () => {
    expect(formatCompactCount(0)).toBe("0");
    expect(formatCompactCount(42)).toBe("42");
    expect(formatCompactCount(999)).toBe("999");
    expect(formatCompactCount(1_000)).toBe("1K");
    expect(formatCompactCount(14_200)).toBe("14.2K");
    expect(formatCompactCount(169_843)).toBe("169.8K");
    expect(formatCompactCount(999_950)).toBe("1M");
    expect(formatCompactCount(16_900_000)).toBe("16.9M");
    expect(formatCompactCount(2_000_000)).toBe("2M");
    expect(formatCompactCount(2_600_000_000)).toBe("2.6B");
    expect(formatCompactCount(-1_500)).toBe("-1.5K");
    expect(formatCompactCount(Number.NaN)).toBe("0");
    expect(formatCompactCount(Number.POSITIVE_INFINITY)).toBe("0");
  });
});

describe("computeHeatmapLevel", () => {
  test("maps values cleanly across 5 luminance tiers (0..4)", () => {
    expect(computeHeatmapLevel(0, 100)).toBe(0);
    expect(computeHeatmapLevel(-5, 100)).toBe(0);
    expect(computeHeatmapLevel(50, 0)).toBe(0);
    expect(computeHeatmapLevel(Number.NaN, 100)).toBe(0);

    expect(computeHeatmapLevel(1, 100)).toBe(1);
    expect(computeHeatmapLevel(25, 100)).toBe(1);
    expect(computeHeatmapLevel(26, 100)).toBe(2);
    expect(computeHeatmapLevel(50, 100)).toBe(2);
    expect(computeHeatmapLevel(51, 100)).toBe(3);
    expect(computeHeatmapLevel(75, 100)).toBe(3);
    expect(computeHeatmapLevel(76, 100)).toBe(4);
    expect(computeHeatmapLevel(100, 100)).toBe(4);
  });
});

describe("buildHeatmapGrid", () => {
  test("constructs 7x26 daily grid aligned to Mon..Sun with future cells and localized month labels", () => {
    // Anchor on Thu 2026-12-03 so Fri/Sat/Sun (rows 4..6) of last column are future
    const days = makeLinearDays(2026, 12, 3, 182);
    const zhGrid = buildHeatmapGrid(days, "daily", "zh-CN");
    const enGrid = buildHeatmapGrid(days, "daily", "en");

    expect(zhGrid.columns).toBe(26);
    expect(zhGrid.rows).toBe(7);
    expect(zhGrid.weeks.length).toBe(26);
    expect(zhGrid.cells.length).toBe(182);
    for (const week of zhGrid.weeks) {
      expect(week.length).toBe(7);
    }

    // Last week starts Monday 2026-11-30; Thursday is row 3; Fri-Sun (rows 4-6) are future
    const lastWeek = zhGrid.weeks[25];
    expect(lastWeek[0].date).toBe("2026-11-30");
    expect(lastWeek[3].date).toBe("2026-12-03");
    expect(lastWeek[3].isFuture).toBe(false);
    expect(lastWeek[4].isFuture).toBe(true);
    expect(lastWeek[4].level).toBe(0);
    expect(lastWeek[6].isFuture).toBe(true);

    // Peak cell achieves level 4; zero-activity cells remain level 0
    expect(zhGrid.cells.some((c) => !c.isFuture && c.level === 4)).toBe(true);
    expect(zhGrid.cells.some((c) => !c.isFuture && c.turns === 0 && c.level === 0)).toBe(true);

    // Localized non-overlapping month labels (each separated by >= 2 columns)
    expect(zhGrid.monthLabels.length).toBeGreaterThanOrEqual(5);
    expect(zhGrid.monthLabels.every((m) => m.label.endsWith("月"))).toBe(true);
    expect(enGrid.monthLabels.map((m) => m.label)).toContain("Jul");
    expect(enGrid.monthLabels.map((m) => m.label)).toContain("Nov");
    for (let i = 1; i < zhGrid.monthLabels.length; i += 1) {
      expect(zhGrid.monthLabels[i].col - zhGrid.monthLabels[i - 1].col).toBeGreaterThanOrEqual(2);
    }
  });

  test("weekly mode shades every non-future cell in a column uniformly by week intensity", () => {
    const days = makeLinearDays(2026, 12, 3, 182);
    const grid = buildHeatmapGrid(days, "weekly", "en");

    for (const week of grid.weeks) {
      const activeCells = week.filter((c) => !c.isFuture);
      expect(activeCells.length).toBeGreaterThan(0);
      const firstLevel = activeCells[0].level;
      for (const cell of activeCells) {
        expect(cell.level).toBe(firstLevel);
        expect(cell.metricValue).toBe(activeCells[0].metricValue);
      }
    }
    expect(grid.weeks.some((w) => w[0].level === 4)).toBe(true);
  });

  test("cumulative mode produces monotonically non-decreasing cumulative turns and levels", () => {
    const days = makeLinearDays(2026, 12, 3, 182);
    const grid = buildHeatmapGrid(days, "cumulative", "en");

    const realCells = grid.cells.filter((c) => !c.isFuture);
    expect(realCells.length).toBeGreaterThan(170);
    for (let i = 1; i < realCells.length; i += 1) {
      expect(realCells[i].cumulativeTurns).toBeGreaterThanOrEqual(realCells[i - 1].cumulativeTurns);
      expect(realCells[i].level).toBeGreaterThanOrEqual(realCells[i - 1].level);
    }
    expect(realCells[realCells.length - 1].level).toBe(4);
  });

  test("handles empty days array gracefully with zero NaNs and all level-0 squares", () => {
    const emptyDaily = buildHeatmapGrid([], "daily", "zh-CN", { referenceDate: "2026-12-03" });
    const emptyWeekly = buildHeatmapGrid([], "weekly", "en", { referenceDate: "2026-12-03" });
    const emptyCum = buildHeatmapGrid([], "cumulative", "en", { referenceDate: "2026-12-03" });

    for (const grid of [emptyDaily, emptyWeekly, emptyCum]) {
      expect(grid.cells.length).toBe(182);
      expect(grid.maxValue).toBe(0);
      expect(grid.totalTurns).toBe(0);
      expect(grid.totalSessions).toBe(0);
      expect(grid.cells.every((c) => c.level === 0 && Number.isFinite(c.metricValue))).toBe(true);
      expect(grid.monthLabels.length).toBeGreaterThanOrEqual(5);
    }
  });
});

describe("buildRecentBars", () => {
  test("extracts exactly 24 chronological bars with baseline nubs for zero days and peak ratio 1", () => {
    const days = makeLinearDays(2026, 12, 3, 40);
    const bars = buildRecentBars(days, 24);

    expect(bars.length).toBe(24);
    expect(bars[bars.length - 1].date).toBe("2026-12-03");
    expect(bars[0].date).toBe("2026-11-10");
    expect(bars.some((b) => b.level === 4 && b.ratio === 1 && b.heightPercent === 100)).toBe(true);
    expect(bars.some((b) => b.value === 0 && b.heightPercent === 0 && b.level === 0)).toBe(true);

    // Left-pads cleanly when fewer than 24 days or empty input
    const shortBars = buildRecentBars(days.slice(-5), 24);
    expect(shortBars.length).toBe(24);
    expect(shortBars.slice(0, 19).every((b) => b.value === 0 && b.heightPercent === 0)).toBe(true);

    const emptyBars = buildRecentBars([], 24, "2026-12-03");
    expect(emptyBars.length).toBe(24);
    expect(emptyBars.every((b) => b.value === 0 && b.ratio === 0 && b.level === 0)).toBe(true);
  });
});

describe("Concave-flared top docking SVG geometry & CSS", () => {
  test("buildConcaveShellPaths generates exact 10px concave fillets, 348px body, 18px bottom radius, and zero top stroke", () => {
    const geom = buildConcaveShellPaths(368, 452, 10, 18);
    expect(geom.width).toBe(368);
    expect(geom.height).toBe(452);
    expect(geom.shoulder).toBe(10);
    expect(geom.bottomRadius).toBe(18);
    expect(geom.bodyWidth).toBe(348);

    // Closed fill starts at top-left menu-bar edge with exact 10px concave fillet & mirror right ear
    expect(geom.fillPath).toContain("M 0,0 Q 10,0 10,10");
    expect(geom.fillPath).toContain("Q 358,0 368,0 Z");
    expect(geom.fillPath).toContain("A 18,18 0 0 0 28,452");
    expect(geom.fillPath).toContain("A 18,18 0 0 0 358,434");

    // Hairline rim stroke is open (no closing Z -> ZERO top seam along menu bar!)
    expect(geom.strokePath.trim().endsWith("Z")).toBe(false);
    expect(geom.strokePath).toContain("Q 10.5,0.5 10.5,10.5");
    expect(geom.strokePath).toContain("Q 357.5,0.5 367.5,0.5");
    expect(geom.clipPath).toBe(`path("${geom.fillPath}")`);
  });

  test("popover.css & ConcaveShell enforce compact 368x452 flush top docking, obsidian/alabaster glass, and 16px floating fallback", () => {
    const popoverCss = readFileSync(resolve(import.meta.dir, "../../styles/popover.css"), "utf-8");
    const shellTsx = readFileSync(resolve(import.meta.dir, "../../popover/ConcaveShell.tsx"), "utf-8");

    expect(popoverCss).toContain("box-sizing: border-box;");

    const dockedViewport = /\.popover-viewport\.is-docked\s*\{([^}]+)\}/.exec(popoverCss)?.[1] ?? "";
    expect(dockedViewport).toContain("padding: 0 0 16px 0;");

    const dockedShell = /\.popover-shell\.is-docked\s*\{([^}]+)\}/.exec(popoverCss)?.[1] ?? "";
    expect(dockedShell).toContain("width: 368px;");
    expect(dockedShell).toContain("height: min(452px, calc(100vh - 16px));");

    const dockedContent =
      /\.popover-shell\.is-docked\s+\.pop-shell-content\s*\{([^}]+)\}/.exec(popoverCss)?.[1] ?? "";
    expect(dockedContent).toContain("padding: 10px 24px 11px 24px;");

    const floatingShell = /\.popover-shell\.is-floating\s*\{([^}]+)\}/.exec(popoverCss)?.[1] ?? "";
    expect(floatingShell).toContain("width: 348px;");
    expect(floatingShell).toContain("border-radius: 16px;");

    expect(popoverCss).toContain("--pop-shell-top: rgba(14, 16, 24, 0.44);");
    expect(popoverCss).toContain("--pop-shell-top: rgba(250, 251, 255, 0.42);");
    expect(popoverCss).not.toContain("filter: var(--pop-drop-shadow);");
    expect(popoverCss).toContain("--pop-emerald: #22c55e;");
    expect(popoverCss).toContain("--pop-emerald: #15803d;");

    expect(shellTsx).toContain("const DEFAULT_DOCKED_WIDTH = 368;");
    expect(shellTsx).toContain("const DEFAULT_DOCKED_HEIGHT = 452;");
    expect(shellTsx).toContain("shoulder = 10");
    expect(shellTsx).toContain("bottomRadius = 18");
    expect(shellTsx).toContain("const shadowApron = 16;");
    expect(shellTsx).toContain("buildConcaveShellPaths");
    expect(shellTsx).toContain("pop-shell-shadow");
  });
});

describe("Demo IPC mocks: getActivityHeatmap & setPopoverPinned", () => {
  beforeEach(() => {
    __resetDemoStateForTests();
  });

  afterEach(() => {
    __resetDemoStateForTests();
  });

  test("getActivityHeatmap returns rich deterministic 182-day datasets with consistent aggregates per harness", async () => {
    const allReport = await humaApi.getActivityHeatmap();
    expect(allReport.harness).toBeNull();
    expect(allReport.days.length).toBe(182);
    expect(allReport.todayTurns).toBeGreaterThan(0);
    expect(allReport.todaySessions).toBeGreaterThan(0);
    expect(allReport.last30dTurns).toBeGreaterThan(allReport.todayTurns);
    expect(allReport.totalTurns).toBeGreaterThan(allReport.last30dTurns);
    expect(allReport.activeDays30d).toBeGreaterThan(0);
    expect(allReport.activeDays30d).toBeLessThanOrEqual(30);

    // Exact aggregate consistency against days array
    const sumTurns = allReport.days.reduce((acc, d) => acc + d.turns, 0);
    const sumSessions = allReport.days.reduce((acc, d) => acc + d.sessions, 0);
    const maxTurns = allReport.days.reduce((acc, d) => Math.max(acc, d.turns), 0);
    const lastDay = allReport.days[allReport.days.length - 1];
    expect(allReport.totalTurns).toBe(sumTurns);
    expect(allReport.totalSessions).toBe(sumSessions);
    expect(allReport.peakDailyTurns).toBe(maxTurns);
    expect(allReport.todayTurns).toBe(lastDay.turns);
    expect(allReport.todaySessions).toBe(lastDay.sessions);

    // Scoped harness returns distinct profile
    const agyReport = await humaApi.getActivityHeatmap({ harness: "antigravity", days: 182 });
    const claudeReport = await humaApi.getActivityHeatmap({ harness: "claude-code", days: 182 });
    expect(agyReport.harness).toBe("antigravity");
    expect(claudeReport.harness).toBe("claude-code");
    expect(agyReport.totalTurns).not.toBe(allReport.totalTurns);
    expect(agyReport.totalTurns).not.toBe(claudeReport.totalTurns);
  });

  test("setPopoverPinned toggles pinned state cleanly and resets between tests", async () => {
    expect(await humaApi.setPopoverPinned(true)).toEqual({ pinned: true });
    expect(await humaApi.setPopoverPinned(false)).toEqual({ pinned: false });
  });
});

describe("Popover redesign i18n en <-> zh-CN 100% key parity", () => {
  function flattenSchema(obj: unknown, prefix = ""): Record<string, string> {
    const out: Record<string, string> = {};
    if (obj && typeof obj === "object" && !Array.isArray(obj)) {
      for (const [k, v] of Object.entries(obj as Record<string, unknown>)) {
        const path = prefix ? `${prefix}.${k}` : k;
        if (v && typeof v === "object" && !Array.isArray(v)) {
          Object.assign(out, flattenSchema(v, path));
        } else {
          out[path] = Array.isArray(v) ? `array(${v.length})` : typeof v;
        }
      }
    }
    return out;
  }

  test("en and zh-CN bundles stay 100% key- and type-matched including new popover redesign keys", () => {
    const zh = flattenSchema(TRANSLATIONS["zh-CN"]);
    const en = flattenSchema(TRANSLATIONS.en);
    expect(Object.keys(zh).sort()).toEqual(Object.keys(en).sort());
    expect(zh).toEqual(en);

    const trZh = getTranslations("zh-CN");
    const trEn = getTranslations("en");
    expect(trZh.popover.openMainBtn).toBe("打开主窗口");
    expect(trEn.popover.openMainBtn).toBe("Open Huma");
    expect(trZh.popover.heatmapTitle).toBe("会话活动");
    expect(trEn.popover.heatmapTitle).toBe("Session Activity");
    expect(trZh.popover.heatmapDailyTooltip("2026-12-03", 14, "386")).toBe(
      "2026-12-03 · 14 会话 · 386 轮次",
    );
    expect(trEn.popover.heatmapDailyTooltip("2026-12-03", 14, "386")).toBe(
      "2026-12-03 · 14 sessions · 386 turns",
    );
    expect(trZh.popover.updatedAt("18:05")).toBe("更新于 18:05");
    expect(trEn.popover.updatedAt("18:05")).toBe("Updated 18:05");
  });
});
