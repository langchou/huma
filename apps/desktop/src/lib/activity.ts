import type { TranslationBundle } from "./i18n.ts";
import type { GitLogEntry, HarnessType, Locale } from "./types.ts";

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
