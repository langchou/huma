import type { TranslationBundle } from "./i18n.ts";
import type {
  ActivityHeatmapDay,
  ActivityHeatmapReport,
  GitLogEntry,
  HarnessType,
  Locale,
} from "./types.ts";

export type ActivityMode = "day" | "week";

export interface ActivityCommitLike {
  authoredAt: string;
}

export interface ActivityPoint {
  index: number;
  label: string;
  bucketCount: number;
  cumulative: number;
}

export interface ActivitySeries {
  mode: ActivityMode;
  /** 24 hourly slots for day (0..23), 7 daily slots for week (0..6, Mon..Sun). */
  totalBuckets: number;
  /** Inclusive active bucket index for `nowMs`. */
  currentBucketIndex: number;
  /** Cumulative points from slot 0..currentBucketIndex. */
  current: ActivityPoint[];
  /** Cumulative points for the full comparison period (yesterday or last week). */
  previous: ActivityPoint[];
  /** Total commits so far in current period (today / this week). */
  currentTotal: number;
  /** Total commits across the full comparison period (yesterday / last week). */
  previousTotal: number;
  /** Comparison period cumulative total at the same elapsed slot (`currentBucketIndex`). */
  previousAtSamePoint: number;
  /** Pace-projected end-of-period total (>= currentTotal). */
  forecastTotal: number;
  /** `currentTotal - previousAtSamePoint`. */
  delta: number;
  /** X-axis tick labels anchored at bucket indices. */
  xTicks: Array<{ index: number; label: string }>;
  /** Upper Y scale bound across current, previous, and forecast (at least 1). */
  maxValue: number;
}

const WEEKDAYS_EN = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"] as const;
const WEEKDAYS_ZH = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"] as const;

function startOfLocalDay(year: number, month: number, day: number): number {
  return new Date(year, month, day, 0, 0, 0, 0).getTime();
}

function localDayDiff(fromMidnight: Date, target: Date): number {
  const utcFrom = Date.UTC(
    fromMidnight.getFullYear(),
    fromMidnight.getMonth(),
    fromMidnight.getDate(),
  );
  const utcTarget = Date.UTC(target.getFullYear(), target.getMonth(), target.getDate());
  return Math.round((utcTarget - utcFrom) / 86_400_000);
}

/**
 * Pure, deterministic builder that transforms real Huma commit timestamps into
 * cumulative Day (hourly 00..23 vs yesterday) or Week (Mon..Sun vs last week)
 * trend series with a damped pace forecast.
 */
export function buildActivitySeries(
  commits: ReadonlyArray<ActivityCommitLike>,
  mode: ActivityMode,
  nowMs: number = Date.now(),
  locale: Locale = "en",
): ActivitySeries {
  const now = new Date(nowMs);
  const y = now.getFullYear();
  const m = now.getMonth();
  const d = now.getDate();

  if (mode === "day") {
    const totalBuckets = 24;
    const currentBucketIndex = Math.max(0, Math.min(23, now.getHours()));
    const todayStart = startOfLocalDay(y, m, d);
    const tomorrowStart = startOfLocalDay(y, m, d + 1);
    const yesterdayStart = startOfLocalDay(y, m, d - 1);

    const curBuckets = new Array<number>(totalBuckets).fill(0);
    const prevBuckets = new Array<number>(totalBuckets).fill(0);

    for (const c of commits) {
      const ts = Date.parse(c.authoredAt);
      if (Number.isNaN(ts)) continue;
      if (ts >= todayStart && ts < tomorrowStart && ts <= nowMs) {
        const hour = Math.max(0, Math.min(currentBucketIndex, new Date(ts).getHours()));
        curBuckets[hour] += 1;
      } else if (ts >= yesterdayStart && ts < todayStart) {
        const hour = Math.max(0, Math.min(23, new Date(ts).getHours()));
        prevBuckets[hour] += 1;
      }
    }

    const current: ActivityPoint[] = [];
    let curSum = 0;
    for (let i = 0; i <= currentBucketIndex; i += 1) {
      curSum += curBuckets[i];
      current.push({
        index: i,
        label: String(i).padStart(2, "0"),
        bucketCount: curBuckets[i],
        cumulative: curSum,
      });
    }

    const previous: ActivityPoint[] = [];
    let prevSum = 0;
    for (let i = 0; i < totalBuckets; i += 1) {
      prevSum += prevBuckets[i];
      previous.push({
        index: i,
        label: String(i).padStart(2, "0"),
        bucketCount: prevBuckets[i],
        cumulative: prevSum,
      });
    }

    const currentTotal = curSum;
    const previousTotal = prevSum;
    const previousAtSamePoint = previous[currentBucketIndex]?.cumulative ?? 0;
    const delta = currentTotal - previousAtSamePoint;

    const elapsedHours = Math.max(0.25, Math.min(24, (nowMs - todayStart) / 3_600_000));
    let forecastTotal = currentTotal;
    if (currentTotal > 0 && currentBucketIndex < 23) {
      // Damp very early morning extrapolation (first 4 hours) so forecasts stay realistic
      const effectiveElapsed = Math.max(4, elapsedHours);
      const paceProjection = Math.round(currentTotal * (24 / effectiveElapsed));
      const remainingYesterday = Math.max(0, previousTotal - previousAtSamePoint);
      const blended =
        remainingYesterday > 0
          ? Math.round((paceProjection + (currentTotal + remainingYesterday)) / 2)
          : paceProjection;
      forecastTotal = Math.max(currentTotal, blended);
    }

    const maxValue = Math.max(1, currentTotal, previousTotal, forecastTotal);
    return {
      mode,
      totalBuckets,
      currentBucketIndex,
      current,
      previous,
      currentTotal,
      previousTotal,
      previousAtSamePoint,
      forecastTotal,
      delta,
      xTicks: [
        { index: 0, label: "00" },
        { index: 6, label: "06" },
        { index: 12, label: "12" },
        { index: 18, label: "18" },
      ],
      maxValue,
    };
  }

  // Mode: "week" — ISO Monday..Sunday local calendar week vs previous week
  const totalBuckets = 7;
  const dayOfWeek = (now.getDay() + 6) % 7; // Mon=0 .. Sun=6
  const currentBucketIndex = dayOfWeek;
  const thisWeekStartDate = new Date(y, m, d - dayOfWeek, 0, 0, 0, 0);
  const thisWeekStart = thisWeekStartDate.getTime();
  const nextWeekStart = startOfLocalDay(y, m, d - dayOfWeek + 7);
  const lastWeekStartDate = new Date(y, m, d - dayOfWeek - 7, 0, 0, 0, 0);
  const lastWeekStart = lastWeekStartDate.getTime();

  const curBuckets = new Array<number>(totalBuckets).fill(0);
  const prevBuckets = new Array<number>(totalBuckets).fill(0);

  for (const c of commits) {
    const ts = Date.parse(c.authoredAt);
    if (Number.isNaN(ts)) continue;
    if (ts >= thisWeekStart && ts < nextWeekStart && ts <= nowMs) {
      const idx = localDayDiff(thisWeekStartDate, new Date(ts));
      if (idx >= 0 && idx < totalBuckets) {
        curBuckets[Math.min(idx, currentBucketIndex)] += 1;
      }
    } else if (ts >= lastWeekStart && ts < thisWeekStart) {
      const idx = localDayDiff(lastWeekStartDate, new Date(ts));
      if (idx >= 0 && idx < totalBuckets) {
        prevBuckets[idx] += 1;
      }
    }
  }

  const labels = locale === "zh-CN" ? WEEKDAYS_ZH : WEEKDAYS_EN;

  const current: ActivityPoint[] = [];
  let curSum = 0;
  for (let i = 0; i <= currentBucketIndex; i += 1) {
    curSum += curBuckets[i];
    current.push({
      index: i,
      label: labels[i],
      bucketCount: curBuckets[i],
      cumulative: curSum,
    });
  }

  const previous: ActivityPoint[] = [];
  let prevSum = 0;
  for (let i = 0; i < totalBuckets; i += 1) {
    prevSum += prevBuckets[i];
    previous.push({
      index: i,
      label: labels[i],
      bucketCount: prevBuckets[i],
      cumulative: prevSum,
    });
  }

  const currentTotal = curSum;
  const previousTotal = prevSum;
  const previousAtSamePoint = previous[currentBucketIndex]?.cumulative ?? 0;
  const delta = currentTotal - previousAtSamePoint;

  const elapsedDays = Math.max(0.5, Math.min(7, (nowMs - thisWeekStart) / 86_400_000));
  let forecastTotal = currentTotal;
  if (currentTotal > 0 && currentBucketIndex < 6) {
    const effectiveDays = Math.max(1.5, elapsedDays);
    const paceProjection = Math.round(currentTotal * (7 / effectiveDays));
    const remainingLastWeek = Math.max(0, previousTotal - previousAtSamePoint);
    const blended =
      remainingLastWeek > 0
        ? Math.round((paceProjection + (currentTotal + remainingLastWeek)) / 2)
        : paceProjection;
    forecastTotal = Math.max(currentTotal, blended);
  }

  const maxValue = Math.max(1, currentTotal, previousTotal, forecastTotal);
  return {
    mode,
    totalBuckets,
    currentBucketIndex,
    current,
    previous,
    currentTotal,
    previousTotal,
    previousAtSamePoint,
    forecastTotal,
    delta,
    xTicks: labels.map((label, index) => ({ index, label })),
    maxValue,
  };
}

/**
 * Filters a commit list to commits touching sessions owned by `harness`,
 * using both explicit `slug -> harness` mappings and session-slug prefixes.
 */
export function filterCommitsByHarness(
  commits: ReadonlyArray<GitLogEntry>,
  harness: HarnessType | "all",
  slugToHarness: ReadonlyMap<string, HarnessType> | Readonly<Record<string, HarnessType>>,
): GitLogEntry[] {
  if (harness === "all") return [...commits];

  const isMap = slugToHarness instanceof Map;
  const recordMap = isMap ? null : (slugToHarness as Readonly<Record<string, HarnessType>>);
  const lookup = (key: string): HarnessType | undefined =>
    isMap ? slugToHarness.get(key) : recordMap?.[key];

  const prefixes: string[] = [`${harness}-`];
  if (harness === "claude-code") prefixes.push("claude-");
  if (harness === "gemini-cli") prefixes.push("gemini-");

  return commits.filter((commit) => {
    const candidates: string[] = [...commit.sessionsTouched];
    const trailerSession = commit.trailers?.["Huma-Session"];
    if (typeof trailerSession === "string" && trailerSession.trim()) {
      candidates.push(trailerSession.trim());
    }
    for (const raw of candidates) {
      const normalized = raw.trim();
      if (!normalized) continue;
      const slashIdx = normalized.lastIndexOf("/");
      const slug = slashIdx >= 0 ? normalized.slice(slashIdx + 1) : normalized;
      const mapped = lookup(normalized) ?? lookup(slug);
      if (mapped) {
        if (mapped === harness) return true;
        continue;
      }
      const lowerSlug = slug.toLowerCase();
      if (prefixes.some((p) => lowerSlug.startsWith(p))) {
        return true;
      }
    }
    return false;
  });
}

export interface ActivityDeltaDisplay {
  label: string;
  tooltip: string;
}

/**
 * Formats the activity trend period-over-period delta with explicit semantic context
 * (e.g. "较昨日 -4" / "-4 vs yesterday") instead of a cryptic bare "-4".
 * Returns null when both current and comparison periods have 0 commits.
 */
export function formatActivityDelta(
  series: Pick<ActivitySeries, "mode" | "delta" | "currentTotal" | "previousAtSamePoint">,
  tr: TranslationBundle,
): ActivityDeltaDisplay | null {
  if (series.currentTotal === 0 && series.previousAtSamePoint === 0) {
    return null;
  }
  const signed = series.delta > 0 ? `+${series.delta}` : `${series.delta}`;
  const label =
    series.delta === 0
      ? series.mode === "day"
        ? tr.popover.deltaSameYesterday
        : tr.popover.deltaSameLastWeek
      : series.mode === "day"
        ? tr.popover.deltaVsYesterday(signed)
        : tr.popover.deltaVsLastWeek(signed);

  const tooltip =
    series.mode === "day"
      ? tr.popover.deltaDayTooltip(series.currentTotal, series.previousAtSamePoint)
      : tr.popover.deltaWeekTooltip(series.currentTotal, series.previousAtSamePoint);

  return { label, tooltip };
}

// =============================================================================
// Menubar Popover Redesign Helpers (v2.1.0):
// Compact KPI formatting, 24-bar histogram, 7x26 activity heatmap, concave shell
// =============================================================================

export type HeatmapMode = "daily" | "weekly" | "cumulative";
export type HeatmapLevel = 0 | 1 | 2 | 3 | 4;

export interface HeatmapCell {
  date: string; // YYYY-MM-DD
  col: number; // 0..columns-1
  row: number; // 0..6 (Mon..Sun)
  sessions: number;
  turns: number;
  bytes: number;
  metricValue: number;
  level: HeatmapLevel;
  isFuture: boolean;
  weekSessions: number;
  weekTurns: number;
  cumulativeSessions: number;
  cumulativeTurns: number;
}

export interface HeatmapMonthLabel {
  col: number;
  month: number; // 1..12
  label: string;
}

export interface HeatmapGrid {
  mode: HeatmapMode;
  columns: number;
  rows: 7;
  cells: HeatmapCell[];
  weeks: HeatmapCell[][];
  monthLabels: HeatmapMonthLabel[];
  maxValue: number;
  totalSessions: number;
  totalTurns: number;
}

export interface RecentActivityBar {
  index: number;
  date: string;
  sessions: number;
  turns: number;
  bytes: number;
  value: number;
  ratio: number;
  heightPercent: number;
  level: HeatmapLevel;
}

export interface ConcaveShellGeometry {
  width: number;
  height: number;
  shoulder: number;
  bottomRadius: number;
  bodyWidth: number;
  fillPath: string;
  strokePath: string;
  clipPath: string;
}

const UTC_DAY_MS = 86_400_000;
const MONTHS_EN = [
  "Jan",
  "Feb",
  "Mar",
  "Apr",
  "May",
  "Jun",
  "Jul",
  "Aug",
  "Sep",
  "Oct",
  "Nov",
  "Dec",
] as const;

function trimCompactDecimal(val: number): string {
  return val.toFixed(1).replace(/\.0$/, "");
}

/**
 * Compact tabular numeral formatter for popover KPIs:
 * `0 -> "0"`, `842 -> "842"`, `14200 -> "14.2K"`, `169843 -> "169.8K"`,
 * `16900000 -> "16.9M"`, `2600000000 -> "2.6B"`.
 */
export function formatCompactCount(n: number): string {
  if (!Number.isFinite(n) || n === 0) return "0";
  const sign = n < 0 ? "-" : "";
  const abs = Math.abs(n);
  if (abs < 1_000) {
    return `${sign}${Math.round(abs)}`;
  }
  if (abs < 1_000_000) {
    const k = Math.round((abs / 1_000) * 10) / 10;
    if (k >= 1_000) return `${sign}1M`;
    return `${sign}${trimCompactDecimal(k)}K`;
  }
  if (abs < 1_000_000_000) {
    const m = Math.round((abs / 1_000_000) * 10) / 10;
    if (m >= 1_000) return `${sign}1B`;
    return `${sign}${trimCompactDecimal(m)}M`;
  }
  const b = Math.round((abs / 1_000_000_000) * 10) / 10;
  return `${sign}${trimCompactDecimal(b)}B`;
}

/**
 * Maps an activity value against `max` onto 5 calibrated monochrome luminance levels (`0..4`).
 */
export function computeHeatmapLevel(value: number, max: number): HeatmapLevel {
  if (!Number.isFinite(value) || !Number.isFinite(max) || value <= 0 || max <= 0) {
    return 0;
  }
  const ratio = value / max;
  if (ratio <= 0.25) return 1;
  if (ratio <= 0.5) return 2;
  if (ratio <= 0.75) return 3;
  return 4;
}

function parseYmdUtc(dateStr: string): number | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(dateStr.trim());
  if (!m) return null;
  const year = Number(m[1]);
  const month = Number(m[2]);
  const day = Number(m[3]);
  if (month < 1 || month > 12 || day < 1 || day > 31) return null;
  const utc = Date.UTC(year, month - 1, day);
  const dt = new Date(utc);
  if (
    dt.getUTCFullYear() !== year ||
    dt.getUTCMonth() !== month - 1 ||
    dt.getUTCDate() !== day
  ) {
    return null;
  }
  return utc;
}

function formatYmdUtc(utcMs: number): string {
  const dt = new Date(utcMs);
  const y = dt.getUTCFullYear();
  const m = String(dt.getUTCMonth() + 1).padStart(2, "0");
  const d = String(dt.getUTCDate()).padStart(2, "0");
  return `${y}-${m}-${d}`;
}

function todayLocalAsYmdUtc(): number {
  const now = new Date();
  return Date.UTC(now.getFullYear(), now.getMonth(), now.getDate());
}

function formatMonthLabel(month1Based: number, locale: Locale): string {
  const clamped = Math.max(1, Math.min(12, month1Based));
  return locale === "zh-CN" ? `${clamped}月` : MONTHS_EN[clamped - 1];
}

function indexDaysByDate(days: ReadonlyArray<ActivityHeatmapDay>): {
  byDate: Map<string, ActivityHeatmapDay>;
  maxUtc: number | null;
} {
  const byDate = new Map<string, ActivityHeatmapDay>();
  let maxUtc: number | null = null;
  for (const raw of days) {
    const utc = parseYmdUtc(raw.date);
    if (utc === null) continue;
    const key = formatYmdUtc(utc);
    const sessions = Math.max(0, Number.isFinite(raw.sessions) ? raw.sessions : 0);
    const turns = Math.max(0, Number.isFinite(raw.turns) ? raw.turns : 0);
    const bytes = Math.max(0, Number.isFinite(raw.bytes) ? raw.bytes : 0);
    const prev = byDate.get(key);
    if (prev) {
      prev.sessions += sessions;
      prev.turns += turns;
      prev.bytes += bytes;
    } else {
      byDate.set(key, { date: key, sessions, turns, bytes });
    }
    if (maxUtc === null || utc > maxUtc) {
      maxUtc = utc;
    }
  }
  return { byDate, maxUtc };
}

function dayMetric(day: { turns: number; sessions: number }): number {
  return day.turns > 0 ? day.turns : day.sessions;
}

/**
 * Pure builder for the 7-row (Mon..Sun) x 26-column (182-day / 6-month) GitHub-style
 * rounded-square activity heatmap supporting Daily, Weekly, and Cumulative shading modes
 * plus localized non-overlapping bottom month labels.
 */
export function buildHeatmapGrid(
  days: ReadonlyArray<ActivityHeatmapDay>,
  mode: HeatmapMode,
  locale: Locale = "en",
  options?: { columns?: number; referenceDate?: string },
): HeatmapGrid {
  const columns = Math.max(1, Math.min(53, Math.round(options?.columns ?? 26)));
  const { byDate, maxUtc } = indexDaysByDate(days);
  const refUtc = options?.referenceDate ? parseYmdUtc(options.referenceDate) : null;
  const endUtc = refUtc ?? maxUtc ?? todayLocalAsYmdUtc();

  // Align columns to ISO weeks (Mon=0 .. Sun=6) ending on the week containing `endUtc`
  const endDow = (new Date(endUtc).getUTCDay() + 6) % 7;
  const lastWeekMondayUtc = endUtc - endDow * UTC_DAY_MS;
  const startMondayUtc = lastWeekMondayUtc - (columns - 1) * 7 * UTC_DAY_MS;

  type RawCell = {
    date: string;
    utc: number;
    col: number;
    row: number;
    sessions: number;
    turns: number;
    bytes: number;
    dailyVal: number;
    isFuture: boolean;
  };

  const rawWeeks: RawCell[][] = [];
  const weekMetricTotals = new Array<number>(columns).fill(0);
  const weekTurnsTotals = new Array<number>(columns).fill(0);
  const weekSessionsTotals = new Array<number>(columns).fill(0);

  let maxDaily = 0;
  let totalSessions = 0;
  let totalTurns = 0;

  for (let col = 0; col < columns; col += 1) {
    const colCells: RawCell[] = [];
    for (let row = 0; row < 7; row += 1) {
      const utc = startMondayUtc + (col * 7 + row) * UTC_DAY_MS;
      const date = formatYmdUtc(utc);
      const isFuture = utc > endUtc;
      const entry = isFuture ? undefined : byDate.get(date);
      const sessions = entry?.sessions ?? 0;
      const turns = entry?.turns ?? 0;
      const bytes = entry?.bytes ?? 0;
      const dailyVal = isFuture ? 0 : dayMetric({ turns, sessions });

      if (!isFuture) {
        if (dailyVal > maxDaily) maxDaily = dailyVal;
        weekMetricTotals[col] += dailyVal;
        weekTurnsTotals[col] += turns;
        weekSessionsTotals[col] += sessions;
        totalSessions += sessions;
        totalTurns += turns;
      }

      colCells.push({
        date,
        utc,
        col,
        row,
        sessions,
        turns,
        bytes,
        dailyVal,
        isFuture,
      });
    }
    rawWeeks.push(colCells);
  }

  let maxWeekly = 0;
  for (let col = 0; col < columns; col += 1) {
    if (weekMetricTotals[col] > maxWeekly) maxWeekly = weekMetricTotals[col];
  }

  let totalMetricCumulative = 0;
  for (let col = 0; col < columns; col += 1) {
    totalMetricCumulative += weekMetricTotals[col];
  }

  const maxValue =
    mode === "daily" ? maxDaily : mode === "weekly" ? maxWeekly : totalMetricCumulative;

  const weeks: HeatmapCell[][] = [];
  const cells: HeatmapCell[] = [];
  let runningMetric = 0;
  let runningTurns = 0;
  let runningSessions = 0;

  for (let col = 0; col < columns; col += 1) {
    const outCol: HeatmapCell[] = [];
    for (let row = 0; row < 7; row += 1) {
      const raw = rawWeeks[col][row];
      if (!raw.isFuture) {
        runningMetric += raw.dailyVal;
        runningTurns += raw.turns;
        runningSessions += raw.sessions;
      }

      let metricValue = 0;
      let level: HeatmapLevel = 0;
      if (!raw.isFuture) {
        if (mode === "daily") {
          metricValue = raw.dailyVal;
          level = computeHeatmapLevel(raw.dailyVal, maxDaily);
        } else if (mode === "weekly") {
          metricValue = weekMetricTotals[col];
          level = computeHeatmapLevel(weekMetricTotals[col], maxWeekly);
        } else {
          metricValue = runningMetric;
          level = computeHeatmapLevel(runningMetric, totalMetricCumulative);
        }
      }

      const cell: HeatmapCell = {
        date: raw.date,
        col,
        row,
        sessions: raw.sessions,
        turns: raw.turns,
        bytes: raw.bytes,
        metricValue,
        level,
        isFuture: raw.isFuture,
        weekSessions: weekSessionsTotals[col],
        weekTurns: weekTurnsTotals[col],
        cumulativeSessions: raw.isFuture ? runningSessions : runningSessions,
        cumulativeTurns: raw.isFuture ? runningTurns : runningTurns,
      };
      outCol.push(cell);
      cells.push(cell);
    }
    weeks.push(outCol);
  }

  // Build non-overlapping month labels positioned at each month's starting column
  const monthLabels: HeatmapMonthLabel[] = [];
  let lastLabelCol = -10;
  for (let col = 0; col < columns; col += 1) {
    const colDays = rawWeeks[col];
    const firstOfMonth = colDays.find((d) => !d.isFuture && new Date(d.utc).getUTCDate() === 1);
    if (firstOfMonth) {
      const month = new Date(firstOfMonth.utc).getUTCMonth() + 1;
      if (col - lastLabelCol >= 2) {
        monthLabels.push({ col, month, label: formatMonthLabel(month, locale) });
        lastLabelCol = col;
      }
      continue;
    }
    if (col === 0) {
      // Check if col 1 already contains day 1 of next month to avoid crowding
      const col1HasFirst =
        columns > 1 &&
        rawWeeks[1].some((d) => !d.isFuture && new Date(d.utc).getUTCDate() === 1);
      if (!col1HasFirst) {
        const month = new Date(colDays[0].utc).getUTCMonth() + 1;
        monthLabels.push({ col: 0, month, label: formatMonthLabel(month, locale) });
        lastLabelCol = 0;
      }
    }
  }

  return {
    mode,
    columns,
    rows: 7,
    cells,
    weeks,
    monthLabels,
    maxValue,
    totalSessions,
    totalTurns,
  };
}

/**
 * Builds the 24-bar monochrome vertical histogram for the last `barCount` days,
 * padding missing days with zero-activity baseline nubs.
 */
export function buildRecentBars(
  days: ReadonlyArray<ActivityHeatmapDay>,
  barCount = 24,
  referenceDate?: string,
): RecentActivityBar[] {
  const count = Math.max(1, Math.min(90, Math.round(barCount)));
  const { byDate, maxUtc } = indexDaysByDate(days);
  const refUtc = referenceDate ? parseYmdUtc(referenceDate) : null;
  const endUtc = refUtc ?? maxUtc ?? todayLocalAsYmdUtc();

  const entries: Array<{
    date: string;
    sessions: number;
    turns: number;
    bytes: number;
    value: number;
  }> = [];

  let maxVal = 0;
  for (let offset = count - 1; offset >= 0; offset -= 1) {
    const utc = endUtc - offset * UTC_DAY_MS;
    const date = formatYmdUtc(utc);
    const entry = byDate.get(date);
    const sessions = entry?.sessions ?? 0;
    const turns = entry?.turns ?? 0;
    const bytes = entry?.bytes ?? 0;
    const value = dayMetric({ turns, sessions });
    if (value > maxVal) maxVal = value;
    entries.push({ date, sessions, turns, bytes, value });
  }

  return entries.map((e, index) => {
    const ratio = maxVal > 0 ? e.value / maxVal : 0;
    const heightPercent = e.value <= 0 || maxVal <= 0 ? 0 : Math.max(12, Math.round(ratio * 100));
    return {
      index,
      date: e.date,
      sessions: e.sessions,
      turns: e.turns,
      bytes: e.bytes,
      value: e.value,
      ratio,
      heightPercent,
      level: computeHeatmapLevel(e.value, maxVal),
    };
  });
}

/**
 * Generates precision concave-flared top-docking SVG paths for the macOS menubar popover:
 * - Full width along y=0 (seamless zero-gap merge with the menu bar)
 * - Inverted 14px concave quadratic fillets (`Q 14,0 14,14` left & mirror right)
 * - Smooth 22px bottom corners
 * - Open hairline stroke path with ZERO top border so the ears melt into the menu bar
 */
export function buildConcaveShellPaths(
  width: number,
  height: number,
  shoulder = 14,
  bottomRadius = 22,
): ConcaveShellGeometry {
  const w = Math.max(64, Math.round(width));
  const h = Math.max(64, Math.round(height));
  const s = Math.max(4, Math.min(shoulder, Math.floor(w / 6)));
  const r = Math.max(4, Math.min(bottomRadius, Math.floor((w - s * 2) / 2), Math.floor(h - s)));
  const bodyWidth = w - s * 2;

  const fillPath = [
    `M 0,0`,
    `Q ${s},0 ${s},${s}`,
    `L ${s},${h - r}`,
    `A ${r},${r} 0 0 0 ${s + r},${h}`,
    `L ${w - s - r},${h}`,
    `A ${r},${r} 0 0 0 ${w - s},${h - r}`,
    `L ${w - s},${s}`,
    `Q ${w - s},0 ${w},0`,
    `Z`,
  ].join(" ");

  const sr = Math.max(1, r - 0.5);
  const strokePath = [
    `M 0.5,0.5`,
    `Q ${s + 0.5},0.5 ${s + 0.5},${s + 0.5}`,
    `L ${s + 0.5},${h - r}`,
    `A ${sr},${sr} 0 0 0 ${s + r},${h - 0.5}`,
    `L ${w - s - r},${h - 0.5}`,
    `A ${sr},${sr} 0 0 0 ${w - s - 0.5},${h - r}`,
    `L ${w - s - 0.5},${s + 0.5}`,
    `Q ${w - s - 0.5},0.5 ${w - 0.5},0.5`,
  ].join(" ");

  return {
    width: w,
    height: h,
    shoulder: s,
    bottomRadius: r,
    bodyWidth,
    fillPath,
    strokePath,
    clipPath: `path("${fillPath}")`,
  };
}

export interface HeatmapSessionLike {
  harness: HarnessType;
  updatedAt: string;
  updatedAtMs?: number;
  turnsCount: number;
}

function toLocalYmd(date: Date): string {
  const y = date.getFullYear();
  const m = String(date.getMonth() + 1).padStart(2, "0");
  const d = String(date.getDate()).padStart(2, "0");
  return `${y}-${m}-${d}`;
}

/**
 * Fallback heatmap synthesizer when `get_activity_heatmap` is unavailable or still loading.
 * Derives per-day session & turn totals directly from loaded local sessions.
 */
export function synthesizeFallbackHeatmap(
  sessions: ReadonlyArray<HeatmapSessionLike>,
  harness: HarnessType | "all",
  windowDays = 182,
  nowMs: number = Date.now(),
): ActivityHeatmapReport {
  const safeWindow = Math.max(1, Math.min(366, Math.round(windowDays)));
  const scoped = harness === "all" ? sessions : sessions.filter((s) => s.harness === harness);
  const byDate = new Map<string, ActivityHeatmapDay>();
  const now = new Date(nowMs);
  const todayKey = toLocalYmd(now);

  for (const s of scoped) {
    const parsed =
      typeof s.updatedAtMs === "number" && s.updatedAtMs > 0
        ? s.updatedAtMs
        : Date.parse(s.updatedAt);
    if (!parsed || Number.isNaN(parsed)) continue;
    const key = toLocalYmd(new Date(parsed));
    const existing = byDate.get(key) ?? { date: key, sessions: 0, turns: 0, bytes: 0 };
    existing.sessions += 1;
    existing.turns += Math.max(0, Number.isFinite(s.turnsCount) ? s.turnsCount : 0);
    byDate.set(key, existing);
  }

  const days: ActivityHeatmapDay[] = [];
  for (let offset = safeWindow - 1; offset >= 0; offset -= 1) {
    const dt = new Date(now.getFullYear(), now.getMonth(), now.getDate() - offset, 12, 0, 0, 0);
    const key = toLocalYmd(dt);
    days.push(byDate.get(key) ?? { date: key, sessions: 0, turns: 0, bytes: 0 });
  }

  const todayEntry = byDate.get(todayKey);
  const last30 = days.slice(-30);
  let last30dSessions = 0;
  let last30dTurns = 0;
  let activeDays30d = 0;
  for (const d of last30) {
    last30dSessions += d.sessions;
    last30dTurns += d.turns;
    if (d.turns > 0 || d.sessions > 0) activeDays30d += 1;
  }

  let totalSessions = 0;
  let totalTurns = 0;
  let peakDailyTurns = 0;
  for (const s of scoped) {
    totalSessions += 1;
    totalTurns += Math.max(0, Number.isFinite(s.turnsCount) ? s.turnsCount : 0);
  }
  for (const d of days) {
    if (d.turns > peakDailyTurns) peakDailyTurns = d.turns;
  }

  return {
    harness: harness === "all" ? null : harness,
    days,
    todaySessions: todayEntry?.sessions ?? 0,
    todayTurns: todayEntry?.turns ?? 0,
    last30dSessions,
    last30dTurns,
    totalSessions,
    totalTurns,
    activeDays30d,
    peakDailyTurns,
  };
}
