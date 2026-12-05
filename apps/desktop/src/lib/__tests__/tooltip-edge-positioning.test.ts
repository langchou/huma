import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { computeEdgeSafeTooltipPosition } from "../../popover/ActivityHeatmap.tsx";

describe("computeEdgeSafeTooltipPosition — zero-clip edge-interpolated tooltip math", () => {
  test("maps leftmost to flush-left (0%), middle to centered (50%), and rightmost to flush-right (100%)", () => {
    expect(computeEdgeSafeTooltipPosition(0, 26)).toEqual({
      pct: 0,
      left: "0%",
      transform: "translateX(0%)",
    });
    expect(computeEdgeSafeTooltipPosition(25, 26)).toEqual({
      pct: 100,
      left: "100%",
      transform: "translateX(-100%)",
    });
    expect(computeEdgeSafeTooltipPosition(12, 25)).toEqual({
      pct: 50,
      left: "50%",
      transform: "translateX(-50%)",
    });
    expect(computeEdgeSafeTooltipPosition(0, 24)).toEqual({
      pct: 0,
      left: "0%",
      transform: "translateX(0%)",
    });
    expect(computeEdgeSafeTooltipPosition(23, 24)).toEqual({
      pct: 100,
      left: "100%",
      transform: "translateX(-100%)",
    });
  });

  test("guarantees zero left/right clipping across all columns, container widths, and tooltip widths", () => {
    const counts = [2, 7, 24, 26, 52];
    const containerWidths = [240, 320, 348, 542];
    const tooltipWidths = [120, 185, 235, 320];

    for (const count of counts) {
      let prevPct = -1;
      for (let idx = 0; idx < count; idx += 1) {
        const pos = computeEdgeSafeTooltipPosition(idx, count);
        expect(pos.pct).toBeGreaterThanOrEqual(0);
        expect(pos.pct).toBeLessThanOrEqual(100);
        expect(pos.pct).toBeGreaterThanOrEqual(prevPct);
        prevPct = pos.pct;

        const p = pos.pct / 100;
        for (const containerW of containerWidths) {
          for (const tipW of tooltipWidths) {
            if (tipW > containerW) continue;
            // leftEdge = p * containerW - p * tipW = p * (containerW - tipW)
            const leftEdge = p * containerW - p * tipW;
            const rightEdge = leftEdge + tipW;
            expect(leftEdge).toBeGreaterThanOrEqual(-1e-9);
            expect(rightEdge).toBeLessThanOrEqual(containerW + 1e-9);
          }
        }
      }
    }
  });

  test("clamps out-of-range and degenerate indices safely", () => {
    expect(computeEdgeSafeTooltipPosition(-5, 26)).toEqual({
      pct: 0,
      left: "0%",
      transform: "translateX(0%)",
    });
    expect(computeEdgeSafeTooltipPosition(99, 26)).toEqual({
      pct: 100,
      left: "100%",
      transform: "translateX(-100%)",
    });
    expect(computeEdgeSafeTooltipPosition(0, 1)).toEqual({
      pct: 50,
      left: "50%",
      transform: "translateX(-50%)",
    });
    expect(computeEdgeSafeTooltipPosition(0, 0)).toEqual({
      pct: 50,
      left: "50%",
      transform: "translateX(-50%)",
    });
    expect(computeEdgeSafeTooltipPosition(Number.NaN, 26)).toEqual({
      pct: 50,
      left: "50%",
      transform: "translateX(-50%)",
    });
  });
});

describe("Popover & Overview chart tooltip & histogram spacing contracts", () => {
  const heatmapTsx = readFileSync(
    resolve(import.meta.dir, "../../popover/ActivityHeatmap.tsx"),
    "utf-8",
  );
  const histogramTsx = readFileSync(
    resolve(import.meta.dir, "../../popover/ActivityHistogram.tsx"),
    "utf-8",
  );
  const popoverCss = readFileSync(
    resolve(import.meta.dir, "../../styles/popover.css"),
    "utf-8",
  );
  const appCss = readFileSync(
    resolve(import.meta.dir, "../../styles/app.css"),
    "utf-8",
  );

  test("ActivityHeatmap and ActivityHistogram apply edge-safe left + transform without legacy [16, 84] / [18, 82] clamps", () => {
    expect(heatmapTsx).toContain("computeEdgeSafeTooltipPosition(hovered.col, grid.columns)");
    expect(heatmapTsx).toContain("style={{ left: tooltipPos.left, transform: tooltipPos.transform }}");
    expect(heatmapTsx).not.toContain("Math.max(16, Math.min(84");

    expect(histogramTsx).toContain("computeEdgeSafeTooltipPosition(hovered.index, bars.length)");
    expect(histogramTsx).toContain("style={{ left: tooltipPos.left, transform: tooltipPos.transform }}");
    expect(histogramTsx).not.toContain("Math.max(18, Math.min(82");
  });

  test("popover.css anchors histogram tooltips to full-width .pop-bar-strip and prevents bar track downward bleed into mode pills", () => {
    const barStripRule = /\.pop-bar-strip\s*\{([^}]+)\}/.exec(popoverCss)?.[1] ?? "";
    expect(barStripRule).toContain("position: relative;");

    const barsStageRule = /\.pop-bars-stage\s*\{([^}]+)\}/.exec(popoverCss)?.[1] ?? "";
    expect(barsStageRule).toContain("position: static;");

    const barsTrackRule = /\.pop-bars-track\s*\{([^}]+)\}/.exec(popoverCss)?.[1] ?? "";
    expect(barsTrackRule).toContain("grid-template-rows: minmax(0, 1fr);");

    const barColRule = /\.pop-bar-col\s*\{([^}]+)\}/.exec(popoverCss)?.[1] ?? "";
    expect(barColRule).toContain("min-height: 0;");

    const tooltipRule = /\.pop-chart-tooltip\s*\{([^}]+)\}/.exec(popoverCss)?.[1] ?? "";
    expect(tooltipRule).toContain("max-width: 100%;");
    expect(tooltipRule).not.toContain("!important");

    const heatmapSectionRule = /\.pop-heatmap-section\s*\{([^}]+)\}/.exec(popoverCss)?.[1] ?? "";
    expect(heatmapSectionRule).toContain("gap: 8px;");
  });

  test("app.css scopes .overview-surface .ov-histogram .pop-bars-stage to position: relative without !important tooltip overrides", () => {
    const ovStageRule =
      /\.overview-surface\s+\.ov-histogram\s+\.pop-bars-stage\s*\{([^}]+)\}/.exec(appCss)?.[1] ?? "";
    expect(ovStageRule).toContain("position: relative;");

    const ovTooltipRule =
      /\.overview-surface\s+\.pop-chart-tooltip\s*\{([^}]+)\}/.exec(appCss)?.[1] ?? "";
    expect(ovTooltipRule).not.toContain("transform:");
    expect(ovTooltipRule).not.toContain("!important");
  });
});
