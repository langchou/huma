import { useId } from "react";
import { formatActivityDelta, type ActivitySeries } from "../lib/activity.ts";
import type { TranslationBundle } from "../lib/i18n.ts";

// ============================================================================
// 1. Delicate Hairline Architectural Isometric Memory-Cube & Sync-Node Diagram
// ============================================================================

export interface HumaIsometricIllustrationProps {
  width?: number;
  height?: number;
  className?: string;
}

export function HumaIsometricIllustration({
  width = 122,
  height = 88,
  className,
}: HumaIsometricIllustrationProps) {
  return (
    <svg
      width={width}
      height={height}
      viewBox="0 0 156 108"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      className={className}
      aria-hidden="true"
      style={{ display: "block", flexShrink: 0, color: "var(--fg)" }}
    >
      {/* Subtle architectural dotted projection guides */}
      <path
        d="M30 22 L62 38"
        stroke="currentColor"
        strokeOpacity="0.34"
        strokeWidth="1.05"
        strokeDasharray="2 3"
        strokeLinecap="round"
      />
      <path
        d="M104 42 L134 26 L124 20 L132 13"
        stroke="currentColor"
        strokeOpacity="0.62"
        strokeWidth="1.15"
        strokeDasharray="3 2.5"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      {/* Lower left & right leader traces */}
      <path
        d="M66 80 L40 94"
        stroke="currentColor"
        strokeOpacity="0.55"
        strokeWidth="1.1"
        strokeLinecap="round"
      />
      <path
        d="M90 80 L118 94"
        stroke="currentColor"
        strokeOpacity="0.55"
        strokeWidth="1.1"
        strokeLinecap="round"
      />

      {/* Base floating memory plate (lower deck) */}
      <path
        d="M78 58 L112 75 L78 92 L44 75 Z"
        stroke="currentColor"
        strokeOpacity="0.28"
        strokeWidth="1.05"
        strokeLinejoin="round"
      />
      {/* Base floating memory plate (upper crisp deck) */}
      <path
        d="M78 54 L112 71 L78 88 L44 71 Z"
        fill="currentColor"
        fillOpacity="0.03"
        stroke="currentColor"
        strokeOpacity="0.52"
        strokeWidth="1.15"
        strokeLinejoin="round"
      />

      {/* Isometric central memory cube */}
      {/* Top face subtle editorial wash */}
      <path
        d="M78 14 L104 28 L78 42 L52 28 Z"
        fill="currentColor"
        fillOpacity="0.065"
        stroke="currentColor"
        strokeOpacity="0.84"
        strokeWidth="1.2"
        strokeLinejoin="round"
      />
      {/* Left face */}
      <path
        d="M52 28 L78 42 L78 72 L52 58 Z"
        fill="currentColor"
        fillOpacity="0.02"
        stroke="currentColor"
        strokeOpacity="0.78"
        strokeWidth="1.2"
        strokeLinejoin="round"
      />
      {/* Right face */}
      <path
        d="M104 28 L78 42 L78 72 L104 58 Z"
        fill="currentColor"
        fillOpacity="0.045"
        stroke="currentColor"
        strokeOpacity="0.78"
        strokeWidth="1.2"
        strokeLinejoin="round"
      />
      {/* Delicate internal layer slice representing stacked session turns */}
      <path
        d="M52 43 L78 57 L104 43"
        stroke="currentColor"
        strokeOpacity="0.24"
        strokeWidth="0.95"
        strokeDasharray="2.5 2.5"
        strokeLinecap="round"
        strokeLinejoin="round"
      />

      {/* Tiny crisp directional sync arrow on top face */}
      <path
        d="M74 23 L84 29 L78.5 30.2 L76.5 34.5 Z"
        fill="var(--card)"
        stroke="currentColor"
        strokeOpacity="0.88"
        strokeWidth="1.15"
        strokeLinejoin="round"
      />

      {/* Technical nodes: hollow local nodes + solid synced cloud node */}
      <circle
        cx="27"
        cy="20.5"
        r="2.6"
        fill="var(--bg)"
        stroke="currentColor"
        strokeOpacity="0.45"
        strokeWidth="1.15"
      />
      <circle
        cx="37"
        cy="95.5"
        r="2.8"
        fill="var(--bg)"
        stroke="currentColor"
        strokeOpacity="0.72"
        strokeWidth="1.2"
      />
      <circle
        cx="121"
        cy="95.5"
        r="2.8"
        fill="var(--bg)"
        stroke="currentColor"
        strokeOpacity="0.72"
        strokeWidth="1.2"
      />
      <circle
        cx="134"
        cy="11.5"
        r="3.2"
        fill="currentColor"
        fillOpacity="0.92"
      />
    </svg>
  );
}

// ============================================================================
// 2. Real-Data Smooth Activity Trend SVG Chart (Day / Week + Forecast)
// ============================================================================

export interface ActivityTrendChartProps {
  series: ActivitySeries;
  tr: TranslationBundle;
  compact?: boolean;
}

interface ChartCoord {
  x: number;
  y: number;
}

/**
 * Generates a smooth monotone cubic Bézier path through ordered coordinates
 * without overshooting flat segments (Fritsch-Carlson style clamping).
 */
function buildSmoothPath(coords: ReadonlyArray<ChartCoord>): string {
  if (coords.length === 0) return "";
  if (coords.length === 1) {
    return `M ${coords[0].x.toFixed(1)} ${coords[0].y.toFixed(1)}`;
  }

  let d = `M ${coords[0].x.toFixed(1)} ${coords[0].y.toFixed(1)}`;
  for (let i = 0; i < coords.length - 1; i += 1) {
    const p0 = coords[i];
    const p1 = coords[i + 1];
    const dx = p1.x - p0.x;
    // Flat segments stay razor-straight; transitions ease smoothly
    if (Math.abs(p1.y - p0.y) < 0.05) {
      d += ` L ${p1.x.toFixed(1)} ${p1.y.toFixed(1)}`;
    } else {
      const c1x = p0.x + dx * 0.45;
      const c2x = p1.x - dx * 0.45;
      d += ` C ${c1x.toFixed(1)} ${p0.y.toFixed(1)}, ${c2x.toFixed(1)} ${p1.y.toFixed(1)}, ${p1.x.toFixed(1)} ${p1.y.toFixed(1)}`;
    }
  }
  return d;
}

export function ActivityTrendChart({
  series,
  tr,
  compact = false,
}: ActivityTrendChartProps) {
  const gradId = useId().replace(/:/g, "");
  const vbWidth = compact ? 294 : 760;
  const vbHeight = compact ? 102 : 146;
  const padLeft = 8;
  const padRight = 10;
  const padTop = compact ? 24 : 28;
  const padBottom = 22;

  const plotW = vbWidth - padLeft - padRight;
  const plotH = vbHeight - padTop - padBottom;
  const baseY = padTop + plotH;
  const maxIndex = Math.max(1, series.totalBuckets - 1);
  const yMax = Math.max(1, series.maxValue * 1.16);

  const toX = (idx: number) => padLeft + (idx / maxIndex) * plotW;
  const toY = (val: number) => baseY - (Math.max(0, val) / yMax) * plotH;

  const prevCoords: ChartCoord[] = series.previous.map((pt) => ({
    x: toX(pt.index),
    y: toY(pt.cumulative),
  }));

  const curCoords: ChartCoord[] = series.current.map((pt) => ({
    x: toX(pt.index),
    y: toY(pt.cumulative),
  }));

  const prevPath = buildSmoothPath(prevCoords);
  const curPath = buildSmoothPath(curCoords);

  const lastCur = curCoords[curCoords.length - 1] ?? { x: padLeft, y: baseY };
  const areaPath =
    curCoords.length > 0
      ? `${curPath} L ${lastCur.x.toFixed(1)} ${baseY.toFixed(1)} L ${curCoords[0].x.toFixed(1)} ${baseY.toFixed(1)} Z`
      : "";

  const showForecast =
    series.currentBucketIndex < series.totalBuckets - 1 &&
    (series.forecastTotal > 0 || series.currentTotal > 0);
  const endX = toX(maxIndex);
  const forecastY = toY(series.forecastTotal);
  const showForecastLabel = showForecast && endX - lastCur.x > 52;

  // Clamp callout label cleanly inside viewport so it never clips left/right
  const curLabelX = Math.max(padLeft + 14, Math.min(vbWidth - padRight - 18, lastCur.x));
  const curLabelY = Math.max(13, lastCur.y - 10);
  const forecastLabelY = Math.max(13, forecastY - 10);

  const activityDelta = formatActivityDelta(series, tr);
  const currentLegend =
    series.mode === "day" ? tr.popover.today : tr.popover.thisWeekLegend;
  const prevLegend =
    series.mode === "day" ? tr.popover.yesterday : tr.popover.lastWeekLegend;

  return (
    <div className="activity-chart-wrap">
      <svg
        viewBox={`0 0 ${vbWidth} ${vbHeight}`}
        width="100%"
        role="img"
        aria-label={`${currentLegend}: ${series.currentTotal}`}
        style={{
          display: "block",
          width: "100%",
          height: "auto",
          maxHeight: compact ? 106 : 154,
          overflow: "visible",
        }}
      >
        <defs>
          <linearGradient id={`huma-area-${gradId}`} x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stopColor="var(--fg)" stopOpacity="0.13" />
            <stop offset="100%" stopColor="var(--fg)" stopOpacity="0.0" />
          </linearGradient>
        </defs>

        {/* Whisper-thin baseline */}
        <line
          x1={padLeft}
          y1={baseY}
          x2={vbWidth - padRight}
          y2={baseY}
          stroke="var(--line-2)"
          strokeWidth="1"
        />

        {/* Comparison baseline (yesterday / last week) */}
        {series.previousTotal > 0 && prevPath && (
          <path
            d={prevPath}
            fill="none"
            stroke="var(--chart-baseline)"
            strokeWidth="1.5"
            strokeDasharray="3 3"
            strokeLinecap="round"
          />
        )}

        {/* Current period vertical wash under curve */}
        {series.currentTotal > 0 && areaPath && (
          <path d={areaPath} fill={`url(#huma-area-${gradId})`} />
        )}

        {/* Solid obsidian curve for current period */}
        {curPath && (
          <path
            d={curPath}
            fill="none"
            stroke="var(--fg)"
            strokeWidth="2"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        )}

        {/* Warm terracotta dotted forecast tail */}
        {showForecast && (
          <>
            <line
              x1={lastCur.x}
              y1={lastCur.y}
              x2={endX}
              y2={forecastY}
              stroke="var(--terracotta)"
              strokeWidth="1.65"
              strokeDasharray="2.5 3.5"
              strokeLinecap="round"
            />
            <circle cx={endX} cy={forecastY} r="3.4" fill="var(--terracotta)" />
            {showForecastLabel && (
              <text
                x={endX}
                y={forecastLabelY}
                textAnchor="end"
                fill="var(--terracotta)"
                fontSize={compact ? "11" : "12"}
                fontWeight="600"
                style={{ fontVariantNumeric: "tabular-nums" }}
              >
                ≈ {series.forecastTotal}
              </text>
            )}
          </>
        )}

        {/* Current point obsidian dot & bold value callout */}
        <circle cx={lastCur.x} cy={lastCur.y} r="3.6" fill="var(--fg)" />
        <text
          x={curLabelX}
          y={curLabelY}
          textAnchor="middle"
          fill="var(--fg)"
          fontSize={compact ? "11.5" : "12.5"}
          fontWeight="650"
          style={{ fontVariantNumeric: "tabular-nums" }}
        >
          {series.currentTotal}
        </text>

        {/* Clean X-axis labels */}
        {series.xTicks.map((tick) => {
          const tx = toX(tick.index);
          const anchor =
            tick.index === 0
              ? "start"
              : tick.index === maxIndex
                ? "end"
                : "middle";
          return (
            <text
              key={`${tick.index}-${tick.label}`}
              x={tx}
              y={vbHeight - 4}
              textAnchor={anchor}
              fill="var(--muted)"
              fontSize={compact ? "10.5" : "11.5"}
              fontWeight="480"
              style={{ fontVariantNumeric: "tabular-nums" }}
            >
              {tick.label}
            </text>
          );
        })}
      </svg>

      {/* Editorial legend row matching screenshot */}
      <div className="activity-chart-legend tabular">
        <div className="activity-legend-items">
          <span className="activity-legend-item">
            <span className="legend-swatch solid" aria-hidden="true" />
            <span>{currentLegend}</span>
          </span>
          <span className="activity-legend-item">
            <span className="legend-swatch dashed" aria-hidden="true" />
            <span>{prevLegend}</span>
          </span>
          <span className="activity-legend-item">
            <span className="legend-swatch forecast" aria-hidden="true" />
            <span>{tr.popover.forecast}</span>
          </span>
        </div>
        {activityDelta && (
          <span className="activity-legend-delta" title={activityDelta.tooltip}>
            {activityDelta.label}
          </span>
        )}
      </div>
    </div>
  );
}

// ============================================================================
// 3. Crisp Circular SVG Quota Donut Ring (Sage / Terracotta / Muted Crimson)
// ============================================================================

export interface QuotaDonutRingProps {
  /** Percentage 0..100, or null when remote is local / unlimited. */
  percent: number | null;
  tone?: "normal" | "warn" | "danger";
  size?: number;
  strokeWidth?: number;
  ariaLabel?: string;
}

export function QuotaDonutRing({
  percent,
  tone,
  size = 28,
  strokeWidth = 3.8,
  ariaLabel,
}: QuotaDonutRingProps) {
  const radius = (size - strokeWidth) / 2;
  const circumference = 2 * Math.PI * radius;

  const resolvedTone =
    tone ??
    (percent === null
      ? "normal"
      : percent >= 95
        ? "danger"
        : percent >= 80
          ? "warn"
          : "normal");

  const strokeColor =
    percent === null
      ? "var(--faint)"
      : resolvedTone === "danger"
        ? "var(--red)"
        : resolvedTone === "warn"
          ? "var(--terracotta)"
          : "var(--sage)";

  // Ensure any positive non-zero usage shows a crisp legible arc on a compact ring
  const clamped =
    percent === null
      ? 0
      : percent <= 0
        ? 0
        : Math.min(100, Math.max(4, percent));
  const dashOffset = circumference * (1 - clamped / 100);

  return (
    <svg
      width={size}
      height={size}
      viewBox={`0 0 ${size} ${size}`}
      role={ariaLabel ? "img" : undefined}
      aria-label={ariaLabel}
      aria-hidden={ariaLabel ? undefined : true}
      style={{ display: "block", flexShrink: 0 }}
    >
      <circle
        cx={size / 2}
        cy={size / 2}
        r={radius}
        fill="none"
        stroke="var(--ring-track)"
        strokeWidth={strokeWidth}
      />
      {percent !== null && clamped > 0 && (
        <circle
          cx={size / 2}
          cy={size / 2}
          r={radius}
          fill="none"
          stroke={strokeColor}
          strokeWidth={strokeWidth}
          strokeLinecap="round"
          strokeDasharray={circumference}
          strokeDashoffset={dashOffset}
          transform={`rotate(-90 ${size / 2} ${size / 2})`}
          style={{ transition: "stroke-dashoffset 260ms cubic-bezier(0.16, 1, 0.3, 1)" }}
        />
      )}
    </svg>
  );
}
