import { useMemo, useState } from "react";
import { buildRecentBars, formatCompactCount, type RecentActivityBar } from "../lib/activity.ts";
import type { TranslationBundle } from "../lib/i18n.ts";
import type { ActivityHeatmapDay } from "../lib/types.ts";

export interface ActivityHistogramProps {
  days: ReadonlyArray<ActivityHeatmapDay>;
  last30dTurns: number;
  todayTurns: number;
  tr: TranslationBundle;
  barCount?: number;
}

/**
 * Row 4: 30-Day Activity Bar Chart Strip.
 * Left 30d KPI | Center 24-bar rounded monochrome histogram with interactive tooltip | Right 24h KPI.
 */
export function ActivityHistogram({
  days,
  last30dTurns,
  todayTurns,
  tr,
  barCount = 24,
}: ActivityHistogramProps) {
  const bars = useMemo(() => buildRecentBars(days, barCount), [days, barCount]);
  const [hovered, setHovered] = useState<RecentActivityBar | null>(null);

  const tooltipLeftPct = hovered
    ? Math.max(18, Math.min(82, ((hovered.index + 0.5) / Math.max(1, bars.length)) * 100))
    : 50;

  return (
    <section className="pop-bar-strip" aria-label={tr.popover.bar30dLabel}>
      {/* Left 30d KPI Block */}
      <div className="pop-bar-kpi">
        <span className="pop-bar-kpi-label">{tr.popover.bar30dLabel}</span>
        <span className="pop-bar-kpi-value tabular">{formatCompactCount(last30dTurns)}</span>
        <span className="pop-bar-kpi-sub">{tr.popover.bar30dSub}</span>
      </div>

      {/* Center 24-Bar Monochrome Histogram */}
      <div
        className="pop-bars-stage"
        onMouseLeave={() => setHovered(null)}
        role="img"
        aria-label={tr.popover.bar30dLabel}
      >
        {hovered && (
          <div
            className="pop-chart-tooltip tabular"
            style={{ left: `${tooltipLeftPct}%` }}
            role="status"
          >
            {tr.popover.heatmapDailyTooltip(
              hovered.date,
              hovered.sessions,
              formatCompactCount(hovered.turns),
            )}
          </div>
        )}

        <div className="pop-bars-track">
          {bars.map((bar) => {
            const isActive = hovered?.index === bar.index;
            const barHeightPx =
              bar.heightPercent > 0
                ? Math.max(7, Math.round((bar.heightPercent / 100) * 52))
                : 4;
            return (
              <button
                key={bar.date}
                type="button"
                className={`pop-bar-col ${isActive ? "is-hovered" : ""}`}
                onMouseEnter={() => setHovered(bar)}
                onFocus={() => setHovered(bar)}
                onBlur={() => setHovered((prev) => (prev?.index === bar.index ? null : prev))}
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
      <div className="pop-bar-kpi align-right">
        <span className="pop-bar-kpi-label">{tr.popover.bar1dLabel}</span>
        <span className="pop-bar-kpi-value tabular">{formatCompactCount(todayTurns)}</span>
        <span className="pop-bar-kpi-sub">{tr.popover.bar1dSub}</span>
      </div>
    </section>
  );
}
