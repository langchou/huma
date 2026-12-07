import { type KeyboardEvent, useMemo, useRef, useState } from "react";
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
  columns?: number;
  hideHeader?: boolean;
  hideMonths?: boolean;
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
 * Interactive 7-row x 26-column (182-day / 6-month) activity heatmap with
 * 5-step restrained emerald tonal ramp, Daily / Weekly / Cumulative modes,
 * roving-tabIndex keyboard navigation, and edge-safe hover readouts.
 */
export function ActivityHeatmap({
  days,
  mode,
  onModeChange,
  locale,
  tr,
  className,
  columns = 26,
  hideHeader = false,
  hideMonths = false,
}: ActivityHeatmapProps) {
  const grid = useMemo(
    () => buildHeatmapGrid(days, mode, locale, { columns }),
    [days, mode, locale, columns],
  );
  const [hovered, setHovered] = useState<HeatmapCell | null>(null);
  const [focusedDate, setFocusedDate] = useState<string | null>(null);
  const cellRefs = useRef<Map<string, HTMLButtonElement>>(new Map());
  const modeTabRefs = useRef<Array<HTMLButtonElement | null>>([]);

  const { activeCells, indexByDate } = useMemo(() => {
    const list: HeatmapCell[] = [];
    const map = new Map<string, number>();
    for (const week of grid.weeks) {
      for (const cell of week) {
        if (!cell.isFuture) {
          map.set(cell.date, list.length);
          list.push(cell);
        }
      }
    }
    return { activeCells: list, indexByDate: map };
  }, [grid.weeks]);

  const rovingDate = useMemo(() => {
    if (focusedDate && indexByDate.has(focusedDate)) {
      return focusedDate;
    }
    return activeCells[activeCells.length - 1]?.date ?? null;
  }, [focusedDate, indexByDate, activeCells]);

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

  const focusCell = (target: HeatmapCell | undefined) => {
    if (!target || target.isFuture) return;
    setFocusedDate(target.date);
    setHovered(target);
    cellRefs.current.get(target.date)?.focus();
  };

  const findColumnTarget = (col: number, preferredRow: number): HeatmapCell | undefined => {
    const week = grid.weeks[col];
    if (!week) return undefined;
    const direct = week[preferredRow];
    if (direct && !direct.isFuture) return direct;
    for (let r = Math.min(preferredRow, week.length - 1); r >= 0; r -= 1) {
      if (!week[r].isFuture) return week[r];
    }
    for (let r = preferredRow + 1; r < week.length; r += 1) {
      if (!week[r].isFuture) return week[r];
    }
    return undefined;
  };

  const handleCellKeyDown = (ev: KeyboardEvent<HTMLButtonElement>, cell: HeatmapCell) => {
    const idx = indexByDate.get(cell.date);
    if (idx === undefined) return;

    let target: HeatmapCell | undefined;
    switch (ev.key) {
      case "ArrowUp":
        target = activeCells[Math.max(0, idx - 1)];
        break;
      case "ArrowDown":
        target = activeCells[Math.min(activeCells.length - 1, idx + 1)];
        break;
      case "ArrowLeft":
        for (let c = cell.col - 1; c >= 0; c -= 1) {
          const candidate = findColumnTarget(c, cell.row);
          if (candidate) {
            target = candidate;
            break;
          }
        }
        break;
      case "ArrowRight":
        for (let c = cell.col + 1; c < grid.weeks.length; c += 1) {
          const candidate = findColumnTarget(c, cell.row);
          if (candidate) {
            target = candidate;
            break;
          }
        }
        break;
      case "Home":
        target = activeCells[0];
        break;
      case "End":
        target = activeCells[activeCells.length - 1];
        break;
      default:
        return;
    }

    ev.preventDefault();
    if (target) {
      focusCell(target);
    }
  };

  const handleModeKeyDown = (ev: KeyboardEvent<HTMLButtonElement>, modeIdx: number) => {
    let nextIdx = modeIdx;
    switch (ev.key) {
      case "ArrowLeft":
        nextIdx = (modeIdx - 1 + HEATMAP_MODES.length) % HEATMAP_MODES.length;
        break;
      case "ArrowRight":
        nextIdx = (modeIdx + 1) % HEATMAP_MODES.length;
        break;
      case "Home":
        nextIdx = 0;
        break;
      case "End":
        nextIdx = HEATMAP_MODES.length - 1;
        break;
      default:
        return;
    }
    ev.preventDefault();
    onModeChange(HEATMAP_MODES[nextIdx]);
    modeTabRefs.current[nextIdx]?.focus();
  };

  const tooltipPos = hovered
    ? computeEdgeSafeTooltipPosition(hovered.col, grid.columns)
    : computeEdgeSafeTooltipPosition(0, 1);

  return (
    <section
      className={`pop-heatmap-section${className ? ` ${className}` : ""}`}
      aria-label={tr.popover.heatmapTitle}
    >
      {!hideHeader && (
        <div className="pop-heatmap-head">
          <span className="pop-heatmap-title">{tr.popover.heatmapTitle}</span>
          <div className="pop-heatmap-modes" role="tablist" aria-label={tr.popover.heatmapTitle}>
            {HEATMAP_MODES.map((m, modeIdx) => {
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
                  ref={(el) => {
                    modeTabRefs.current[modeIdx] = el;
                  }}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  tabIndex={active ? 0 : -1}
                  className={`pop-mode-pill ${active ? "active" : ""}`}
                  onClick={() => onModeChange(m)}
                  onKeyDown={(ev) => handleModeKeyDown(ev, modeIdx)}
                >
                  {label}
                </button>
              );
            })}
          </div>
        </div>
      )}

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
          role="group"
          aria-label={tr.popover.heatmapTitle}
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
                const isRovingTarget = cell.date === rovingDate;
                return (
                  <button
                    key={cell.date}
                    ref={(el) => {
                      if (el) {
                        cellRefs.current.set(cell.date, el);
                      } else {
                        cellRefs.current.delete(cell.date);
                      }
                    }}
                    type="button"
                    tabIndex={isRovingTarget ? 0 : -1}
                    className={`pop-heatmap-cell level-${cell.level} ${isSelected ? "is-hovered" : ""}`}
                    aria-label={tip}
                    onMouseEnter={() => setHovered(cell)}
                    onClick={() => {
                      setFocusedDate(cell.date);
                      setHovered(cell);
                    }}
                    onFocus={() => {
                      setFocusedDate(cell.date);
                      setHovered(cell);
                    }}
                    onBlur={() =>
                      setHovered((prev) => (prev?.date === cell.date ? null : prev))
                    }
                    onKeyDown={(ev) => handleCellKeyDown(ev, cell)}
                  />
                );
              })}
            </div>
          ))}
        </div>

        {/* Bottom Month Axis */}
        {!hideMonths && (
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
        )}
      </div>
    </section>
  );
}
