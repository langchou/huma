import { useMemo, useState } from "react";
import {
  buildHeatmapGrid,
  formatCompactCount,
  type HeatmapCell,
  type HeatmapMode,
} from "../lib/activity.ts";
import type { TranslationBundle } from "../lib/i18n.ts";
import type { ActivityHeatmapDay, Locale } from "../lib/types.ts";

export interface ActivityHeatmapProps {
  days: ReadonlyArray<ActivityHeatmapDay>;
  mode: HeatmapMode;
  onModeChange: (mode: HeatmapMode) => void;
  locale: Locale;
  tr: TranslationBundle;
  className?: string;
}

export interface EdgeSafeTooltipPosition {
  pct: number;
  left: string;
  transform: string;
}

/**
 * Computes edge-interpolated horizontal positioning (`left: pct%`, `transform: translateX(-pct%)`)
 * so a floating chart tooltip stays strictly within `[0, containerWidth]` at every index:
 * index 0 is flush-left (`0%`), middle is centered (`50%`), and `count - 1` is flush-right (`100%`).
 */
export function computeEdgeSafeTooltipPosition(
  index: number,
  count: number,
): EdgeSafeTooltipPosition {
  const rawPct =
    !Number.isFinite(index) || !Number.isFinite(count) || count <= 1
      ? 50
      : (Math.max(0, Math.min(count - 1, index)) / (count - 1)) * 100;
  const pct = Math.round(rawPct * 1000) / 1000;
  return {
    pct,
    left: `${pct}%`,
    transform: pct === 0 ? "translateX(0%)" : `translateX(-${pct}%)`,
  };
}

const HEATMAP_MODES: ReadonlyArray<HeatmapMode> = ["daily", "weekly", "cumulative"];

/**
 * Row 5: Interactive 7-row x 26-column (182-day / 6-month) GitHub-style rounded-square
 * monochrome activity heatmap with Daily / Weekly / Cumulative shading & hover readouts.
 */
export function ActivityHeatmap({
  days,
  mode,
  onModeChange,
  locale,
  tr,
  className,
}: ActivityHeatmapProps) {
  const grid = useMemo(
    () => buildHeatmapGrid(days, mode, locale, { columns: 26 }),
    [days, mode, locale],
  );
  const [hovered, setHovered] = useState<HeatmapCell | null>(null);

  const formatCellTooltip = (cell: HeatmapCell): string => {
    if (mode === "weekly") {
      const weekMonday = grid.weeks[cell.col]?.[0]?.date ?? cell.date;
      return tr.popover.heatmapWeeklyTooltip(
        weekMonday,
        cell.weekSessions,
        formatCompactCount(cell.weekTurns),
      );
    }
    if (mode === "cumulative") {
      return tr.popover.heatmapCumulativeTooltip(
        cell.date,
        formatCompactCount(cell.cumulativeTurns),
      );
    }
    return tr.popover.heatmapDailyTooltip(
      cell.date,
      cell.sessions,
      formatCompactCount(cell.turns),
    );
  };

  const tooltipPos = hovered
    ? computeEdgeSafeTooltipPosition(hovered.col, grid.columns)
    : computeEdgeSafeTooltipPosition(0, 1);

  return (
    <section
      className={`pop-heatmap-section${className ? ` ${className}` : ""}`}
      aria-label={tr.popover.heatmapTitle}
    >
      <div className="pop-heatmap-head">
        <span className="pop-heatmap-title">{tr.popover.heatmapTitle}</span>
        <div className="pop-heatmap-modes" role="tablist" aria-label={tr.popover.heatmapTitle}>
          {HEATMAP_MODES.map((m) => {
            const active = mode === m;
            const label =
              m === "daily"
                ? tr.popover.heatmapDaily
                : m === "weekly"
                  ? tr.popover.heatmapWeekly
                  : tr.popover.heatmapCumulative;
            return (
              <button
                key={m}
                type="button"
                role="tab"
                aria-selected={active}
                className={`pop-mode-pill ${active ? "active" : ""}`}
                onClick={() => onModeChange(m)}
              >
                {label}
              </button>
            );
          })}
        </div>
      </div>

      <div className="pop-heatmap-body" onMouseLeave={() => setHovered(null)}>
        {hovered && (
          <div
            className="pop-chart-tooltip pop-heatmap-tooltip tabular"
            style={{ left: tooltipPos.left, transform: tooltipPos.transform }}
            role="status"
          >
            {formatCellTooltip(hovered)}
          </div>
        )}

        <div
          className="pop-heatmap-grid"
          style={{ gridTemplateColumns: `repeat(${grid.columns}, minmax(0, 1fr))` }}
        >
          {grid.weeks.map((week, colIdx) => (
            <div key={week[0]?.date ?? colIdx} className="pop-heatmap-col">
              {week.map((cell) => {
                if (cell.isFuture) {
                  return <span key={cell.date} className="pop-heatmap-cell is-future" aria-hidden="true" />;
                }
                const isSelected =
                  hovered &&
                  (mode === "weekly" ? hovered.col === cell.col : hovered.date === cell.date);
                const tip = formatCellTooltip(cell);
                return (
                  <button
                    key={cell.date}
                    type="button"
                    className={`pop-heatmap-cell level-${cell.level} ${isSelected ? "is-hovered" : ""}`}
                    aria-label={tip}
                    onMouseEnter={() => setHovered(cell)}
                    onFocus={() => setHovered(cell)}
                    onBlur={() =>
                      setHovered((prev) => (prev?.date === cell.date ? null : prev))
                    }
                  />
                );
              })}
            </div>
          ))}
        </div>

        {/* Bottom Month Axis */}
        <div className="pop-heatmap-months" aria-hidden="true">
          {grid.monthLabels.map((m) => {
            const colPct = (m.col / grid.columns) * 100;
            const isNearEnd = m.col >= grid.columns - 3 || colPct > 88;
            const style = isNearEnd
              ? { right: 0 }
              : { left: `${colPct}%` };
            return (
              <span key={`${m.col}-${m.month}`} className="pop-heatmap-month" style={style}>
                {m.label}
              </span>
            );
          })}
        </div>
      </div>
    </section>
  );
}
