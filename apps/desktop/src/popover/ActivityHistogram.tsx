import { type KeyboardEvent, useMemo, useRef, useState } from "react";
import { buildRecentBars, formatCompactCount, type RecentActivityBar } from "../lib/activity.ts";
import type { TranslationBundle } from "../lib/i18n.ts";
import type { ActivityHeatmapDay } from "../lib/types.ts";
import { computeEdgeSafeTooltipPosition } from "./ActivityHeatmap.tsx";

export interface ActivityHistogramProps {
  days: ReadonlyArray<ActivityHeatmapDay>;
  last30dTurns: number;
  todayTurns: number;
  tr: TranslationBundle;
  barCount?: number;
  className?: string;
  barMaxHeight?: number;
  minBarHeight?: number;
  zeroBarHeight?: number;
}

/**
 * 30-Day Activity Bar Chart Strip.
 * Left 30d KPI | Center 24-bar emerald-ramp histogram with roving-tabIndex keyboard
 * navigation & edge-safe tooltip | Right 24h KPI.
 */
export function ActivityHistogram({
  days,
  last30dTurns,
  todayTurns,
  tr,
  barCount = 24,
  className,
  barMaxHeight = 52,
  minBarHeight = 7,
  zeroBarHeight = 4,
}: ActivityHistogramProps) {
  const bars = useMemo(() => buildRecentBars(days, barCount), [days, barCount]);
  const [hovered, setHovered] = useState<RecentActivityBar | null>(null);
  const [focusedIndex, setFocusedIndex] = useState<number | null>(null);
  const barRefs = useRef<Array<HTMLButtonElement | null>>([]);

  const rovingIndex =
    focusedIndex !== null && focusedIndex >= 0 && focusedIndex < bars.length
      ? focusedIndex
      : Math.max(0, bars.length - 1);

  const handleBarKeyDown = (ev: KeyboardEvent<HTMLButtonElement>, index: number) => {
    let nextIndex = index;
    switch (ev.key) {
      case "ArrowLeft":
      case "ArrowUp":
        nextIndex = Math.max(0, index - 1);
        break;
      case "ArrowRight":
      case "ArrowDown":
        nextIndex = Math.min(bars.length - 1, index + 1);
        break;
      case "Home":
        nextIndex = 0;
        break;
      case "End":
        nextIndex = bars.length - 1;
        break;
      default:
        return;
    }
    ev.preventDefault();
    const nextBar = bars[nextIndex];
    if (nextBar) {
      setFocusedIndex(nextIndex);
      setHovered(nextBar);
      barRefs.current[nextIndex]?.focus();
    }
  };

  const tooltipPos = hovered
    ? computeEdgeSafeTooltipPosition(hovered.index, bars.length)
    : computeEdgeSafeTooltipPosition(0, 1);

  return (
    <section
      className={`pop-bar-strip${className ? ` ${className}` : ""}`}
      aria-label={tr.popover.bar30dLabel}
    >
      {/* Left 30d KPI Block */}
      <div className="pop-bar-kpi pop-bar-kpi-start">
        <span className="pop-bar-kpi-label">{tr.popover.bar30dLabel}</span>
        <span className="pop-bar-kpi-value tabular">{formatCompactCount(last30dTurns)}</span>
        <span className="pop-bar-kpi-sub">{tr.popover.bar30dSub}</span>
      </div>

      {/* Center Emerald-Ramp Histogram */}
      <div
        className="pop-bars-stage"
        onMouseLeave={() => setHovered(null)}
        role="group"
        aria-label={tr.popover.bar30dLabel}
      >
        {hovered && (
          <div
            className="pop-chart-tooltip tabular"
            style={{ left: tooltipPos.left, transform: tooltipPos.transform }}
            role="status"
          >
            {tr.popover.heatmapDailyTooltip(
              hovered.date,
              hovered.sessions,
              formatCompactCount(hovered.turns),
            )}
          </div>
        )}

        <div
          className="pop-bars-track"
          style={
            bars.length !== 24
              ? { gridTemplateColumns: `repeat(${bars.length}, minmax(0, 1fr))` }
              : undefined
          }
        >
          {bars.map((bar) => {
            const isActive = hovered?.index === bar.index;
            const barHeightPx =
              bar.heightPercent > 0
                ? Math.max(minBarHeight, Math.round((bar.heightPercent / 100) * barMaxHeight))
                : zeroBarHeight;
            return (
              <button
                key={bar.date}
                ref={(el) => {
                  barRefs.current[bar.index] = el;
                }}
                type="button"
                tabIndex={bar.index === rovingIndex ? 0 : -1}
                className={`pop-bar-col ${isActive ? "is-hovered" : ""}`}
                onMouseEnter={() => setHovered(bar)}
                onClick={() => {
                  setFocusedIndex(bar.index);
                  setHovered(bar);
                }}
                onFocus={() => {
                  setFocusedIndex(bar.index);
                  setHovered(bar);
                }}
                onBlur={() => setHovered((prev) => (prev?.index === bar.index ? null : prev))}
                onKeyDown={(ev) => handleBarKeyDown(ev, bar.index)}
                aria-label={tr.popover.heatmapDailyTooltip(
                  bar.date,
                  bar.sessions,
                  formatCompactCount(bar.turns),
                )}
              >
                <span
                  className={`pop-bar-pill level-${bar.level}`}
                  style={{ height: `${barHeightPx}px` }}
                />
              </button>
            );
          })}
        </div>
      </div>

      {/* Right 24h KPI Block */}
      <div className="pop-bar-kpi align-right pop-bar-kpi-end">
        <span className="pop-bar-kpi-label">{tr.popover.bar1dLabel}</span>
        <span className="pop-bar-kpi-value tabular">{formatCompactCount(todayTurns)}</span>
        <span className="pop-bar-kpi-sub">{tr.popover.bar1dSub}</span>
      </div>
    </section>
  );
}
