import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { synthesizeFallbackHeatmap, type HeatmapSessionLike } from "../activity.ts";

describe("synthesizeFallbackHeatmap — shared local fallback synthesizer", () => {
  const nowMs = new Date(2026, 11, 5, 14, 30, 0, 0).getTime(); // 2026-12-05 14:30 local

  function localIsoDaysAgo(daysAgo: number, hour = 10): string {
    return new Date(2026, 11, 5 - daysAgo, hour, 0, 0, 0).toISOString();
  }

  const sampleSessions: HeatmapSessionLike[] = [
    {
      harness: "antigravity",
      updatedAt: localIsoDaysAgo(0, 9),
      turnsCount: 24,
    },
    {
      harness: "claude-code",
      updatedAt: localIsoDaysAgo(0, 11),
      turnsCount: 16,
    },
    {
      harness: "antigravity",
      updatedAt: localIsoDaysAgo(5, 15),
      turnsCount: 60,
    },
    {
      harness: "codex",
      updatedAt: localIsoDaysAgo(45, 12),
      turnsCount: 95,
    },
    {
      harness: "claude-code",
      updatedAt: "not-a-valid-date",
      turnsCount: 12,
    },
  ];

  test("aggregates 182-day window accurately for all harnesses and per-harness scope", () => {
    const allReport = synthesizeFallbackHeatmap(sampleSessions, "all", 182, nowMs);
    expect(allReport.harness).toBeNull();
    expect(allReport.days.length).toBe(182);
    expect(allReport.days[allReport.days.length - 1].date).toBe("2026-12-05");
    expect(allReport.todaySessions).toBe(2);
    expect(allReport.todayTurns).toBe(40);
    expect(allReport.last30dSessions).toBe(3);
    expect(allReport.last30dTurns).toBe(100);
    expect(allReport.activeDays30d).toBe(2);
    expect(allReport.totalSessions).toBe(5);
    expect(allReport.totalTurns).toBe(207);
    expect(allReport.peakDailyTurns).toBe(95);

    const agyReport = synthesizeFallbackHeatmap(sampleSessions, "antigravity", 182, nowMs);
    expect(agyReport.harness).toBe("antigravity");
    expect(agyReport.days.length).toBe(182);
    expect(agyReport.todaySessions).toBe(1);
    expect(agyReport.todayTurns).toBe(24);
    expect(agyReport.last30dSessions).toBe(2);
    expect(agyReport.last30dTurns).toBe(84);
    expect(agyReport.activeDays30d).toBe(2);
    expect(agyReport.totalSessions).toBe(2);
    expect(agyReport.totalTurns).toBe(84);
    expect(agyReport.peakDailyTurns).toBe(60);

    const codexReport = synthesizeFallbackHeatmap(sampleSessions, "codex", 182, nowMs);
    expect(codexReport.harness).toBe("codex");
    expect(codexReport.todaySessions).toBe(0);
    expect(codexReport.todayTurns).toBe(0);
    expect(codexReport.last30dSessions).toBe(0);
    expect(codexReport.last30dTurns).toBe(0);
    expect(codexReport.totalSessions).toBe(1);
    expect(codexReport.totalTurns).toBe(95);
    expect(codexReport.peakDailyTurns).toBe(95);
  });

  test("handles empty sessions gracefully with zero counts and 182 clean day slots", () => {
    const empty = synthesizeFallbackHeatmap([], "all", 182, nowMs);
    expect(empty.harness).toBeNull();
    expect(empty.days.length).toBe(182);
    expect(empty.todaySessions).toBe(0);
    expect(empty.todayTurns).toBe(0);
    expect(empty.last30dSessions).toBe(0);
    expect(empty.last30dTurns).toBe(0);
    expect(empty.activeDays30d).toBe(0);
    expect(empty.totalSessions).toBe(0);
    expect(empty.totalTurns).toBe(0);
    expect(empty.peakDailyTurns).toBe(0);
  });
});

describe("Unified Desktop Overview <-> Popover parity contracts", () => {
  test("OverviewView reuses shared ActivityHistogram & ActivityHeatmap with per-harness SWR cache and drops legacy ActivityTrendChart", () => {
    const overviewTsx = readFileSync(
      resolve(import.meta.dir, "../../views/OverviewView.tsx"),
      "utf-8",
    );
    const appTsx = readFileSync(resolve(import.meta.dir, "../../App.tsx"), "utf-8");

    // Shared popover visual components & hero calculation
    expect(overviewTsx).toContain('import { ActivityHeatmap } from "../popover/ActivityHeatmap.tsx"');
    expect(overviewTsx).toContain(
      'import { ActivityHistogram } from "../popover/ActivityHistogram.tsx"',
    );
    expect(overviewTsx).toContain("resolvePopoverHeroMetric");
    expect(overviewTsx).toContain("computeHonestSyncCoverage");
    expect(overviewTsx).toContain("synthesizeFallbackHeatmap");

    // Per-harness SWR heatmap cache & real 182-day IPC fetch
    expect(overviewTsx).toContain("const HEATMAP_WINDOW_DAYS = 182;");
    expect(overviewTsx).toContain(
      "heatmapCacheRef = useRef<Map<string, ActivityHeatmapReport>>(new Map())",
    );
    expect(overviewTsx).toContain("humaApi.getActivityHeatmap(");
    expect(overviewTsx).toContain("heatmapCacheRef.current.set(harness, report)");
    expect(overviewTsx).toContain("const cached = heatmapCacheRef.current.get(next)");

    // Legacy standalone Overview visuals replaced
    expect(overviewTsx).not.toContain("ActivityTrendChart");
    expect(overviewTsx).not.toContain("HumaIsometricIllustration");

    // App passes unifiedSessions & refreshToken into OverviewView
    expect(appTsx).toContain("sessions={unifiedSessions}");
    expect(appTsx).toContain("refreshToken={refreshToken}");
  });

  test("app.css scopes Light, explicit Dark, and system Dark --pop-* tokens on .overview-surface without breaking Popover defaults", () => {
    const appCss = readFileSync(resolve(import.meta.dir, "../../styles/app.css"), "utf-8");
    const histogramTsx = readFileSync(
      resolve(import.meta.dir, "../../popover/ActivityHistogram.tsx"),
      "utf-8",
    );
    const heatmapTsx = readFileSync(
      resolve(import.meta.dir, "../../popover/ActivityHeatmap.tsx"),
      "utf-8",
    );

    // Light, explicit Dark, and system Dark token blocks for desktop Overview (5-step Spotify emerald ramp)
    expect(appCss).toContain(".overview-surface {");
    expect(appCss).toContain(':root[data-theme="dark"] .overview-surface {');
    expect(appCss).toContain(':root[data-theme="system"] .overview-surface');
    expect(appCss).toContain("--pop-heat-4: #15803d;");
    expect(appCss).toContain("--pop-heat-4: #1ED760;");
    expect(appCss).toContain("--pop-bar-4: #15803d;");
    expect(appCss).toContain("--pop-bar-4: #1ED760;");

    // Higher-specificity Overview overrides win over popover.css import order
    expect(appCss).toContain(".overview-surface .ov-histogram.pop-bar-strip");
    expect(appCss).toContain(".overview-surface .ov-heatmap.pop-heatmap-section");

    // Popover component defaults remain intact for 368x468 compact popover
    expect(histogramTsx).toContain("barCount = 24");
    expect(histogramTsx).toContain("barMaxHeight = 52");
    expect(heatmapTsx).toContain("colPct > 88");
  });
});
