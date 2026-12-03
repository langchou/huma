import { describe, expect, test } from "bun:test";
import { buildActivitySeries, filterCommitsByHarness } from "../activity.ts";
import { isPopoverWindow } from "../tauri.ts";
import type { GitLogEntry, HarnessType } from "../types.ts";

function localIso(year: number, monthIndex: number, day: number, hour: number, minute = 0): string {
  return new Date(year, monthIndex, day, hour, minute, 0, 0).toISOString();
}

function makeCommit(sha: string, authoredAt: string, sessionsTouched: string[]): GitLogEntry {
  return {
    sha,
    shortSha: sha.slice(0, 7),
    parents: [],
    refs: [],
    branches: ["main"],
    checkpoints: [],
    authorName: "MacBook-Pro",
    authorEmail: "mac@huma.local",
    authoredAt,
    subject: `Snapshot ${sessionsTouched[0] ?? "session"}`,
    body: "",
    trailers: {},
    projectsTouched: ["proj-1"],
    sessionsTouched,
    filesCount: 1,
    insertions: 10,
    deletions: 0,
  };
}

describe("buildActivitySeries", () => {
  test("aggregates day mode into cumulative hourly series vs yesterday with damped forecast", () => {
    // Thursday, Dec 3, 2026 at 12:30 local time
    const nowMs = new Date(2026, 11, 3, 12, 30, 0, 0).getTime();
    const commits = [
      // Today (Dec 3): 1 at 08:15, 2 at 10:05/10:40, 1 at 12:10 -> cumulative 4
      { authoredAt: localIso(2026, 11, 3, 8, 15) },
      { authoredAt: localIso(2026, 11, 3, 10, 5) },
      { authoredAt: localIso(2026, 11, 3, 10, 40) },
      { authoredAt: localIso(2026, 11, 3, 12, 10) },
      // Future timestamp today must be ignored
      { authoredAt: localIso(2026, 11, 3, 15, 0) },
      // Yesterday (Dec 2): 1 at 09:00, 1 at 11:00, 2 at 16:00, 1 at 20:00 -> 2 by 12:00, 5 total
      { authoredAt: localIso(2026, 11, 2, 9, 0) },
      { authoredAt: localIso(2026, 11, 2, 11, 0) },
      { authoredAt: localIso(2026, 11, 2, 16, 0) },
      { authoredAt: localIso(2026, 11, 2, 16, 30) },
      { authoredAt: localIso(2026, 11, 2, 20, 0) },
      // Two days ago -> ignored in day mode
      { authoredAt: localIso(2026, 11, 1, 10, 0) },
      // Invalid timestamp -> ignored safely
      { authoredAt: "not-a-timestamp" },
    ];

    const series = buildActivitySeries(commits, "day", nowMs, "en");
    expect(series.mode).toBe("day");
    expect(series.totalBuckets).toBe(24);
    expect(series.currentBucketIndex).toBe(12);
    expect(series.current.length).toBe(13);
    expect(series.previous.length).toBe(24);

    expect(series.currentTotal).toBe(4);
    expect(series.previousTotal).toBe(5);
    expect(series.previousAtSamePoint).toBe(2);
    expect(series.delta).toBe(2);
    expect(series.forecastTotal).toBeGreaterThanOrEqual(series.currentTotal);
    expect(series.maxValue).toBeGreaterThanOrEqual(series.forecastTotal);

    expect(series.current[7].cumulative).toBe(0);
    expect(series.current[8].cumulative).toBe(1);
    expect(series.current[10].cumulative).toBe(3);
    expect(series.current[12].cumulative).toBe(4);
    expect(series.previous[23].cumulative).toBe(5);

    expect(series.xTicks).toEqual([
      { index: 0, label: "00" },
      { index: 6, label: "06" },
      { index: 12, label: "12" },
      { index: 18, label: "18" },
    ]);
  });

  test("aggregates week mode across Mon..Sun vs previous week with localized ticks", () => {
    // Thursday, Dec 3, 2026 (Mon=Nov 30, Tue=Dec 1, Wed=Dec 2, Thu=Dec 3)
    const nowMs = new Date(2026, 11, 3, 14, 0, 0, 0).getTime();
    const commits = [
      // This week: Mon (1), Tue (2), Thu (1) -> total 4
      { authoredAt: localIso(2026, 10, 30, 10, 0) },
      { authoredAt: localIso(2026, 11, 1, 9, 0) },
      { authoredAt: localIso(2026, 11, 1, 18, 0) },
      { authoredAt: localIso(2026, 11, 3, 11, 0) },
      // Last week (Nov 23..Nov 29): Mon (2), Wed (1), Sat (3) -> 3 by Thu, 6 total
      { authoredAt: localIso(2026, 10, 23, 10, 0) },
      { authoredAt: localIso(2026, 10, 23, 14, 0) },
      { authoredAt: localIso(2026, 10, 25, 16, 0) },
      { authoredAt: localIso(2026, 10, 28, 12, 0) },
      { authoredAt: localIso(2026, 10, 28, 13, 0) },
      { authoredAt: localIso(2026, 10, 28, 15, 0) },
    ];

    const enSeries = buildActivitySeries(commits, "week", nowMs, "en");
    expect(enSeries.mode).toBe("week");
    expect(enSeries.totalBuckets).toBe(7);
    expect(enSeries.currentBucketIndex).toBe(3); // Thursday
    expect(enSeries.current.length).toBe(4);
    expect(enSeries.previous.length).toBe(7);
    expect(enSeries.currentTotal).toBe(4);
    expect(enSeries.previousTotal).toBe(6);
    expect(enSeries.previousAtSamePoint).toBe(3);
    expect(enSeries.delta).toBe(1);
    expect(enSeries.forecastTotal).toBeGreaterThanOrEqual(4);
    expect(enSeries.xTicks.map((t) => t.label)).toEqual([
      "Mon",
      "Tue",
      "Wed",
      "Thu",
      "Fri",
      "Sat",
      "Sun",
    ]);

    const zhSeries = buildActivitySeries(commits, "week", nowMs, "zh-CN");
    expect(zhSeries.xTicks.map((t) => t.label)).toEqual([
      "周一",
      "周二",
      "周三",
      "周四",
      "周五",
      "周六",
      "周日",
    ]);
  });

  test("handles empty commit history cleanly with zero NaNs", () => {
    const nowMs = new Date(2026, 11, 3, 9, 0, 0, 0).getTime();
    const dayEmpty = buildActivitySeries([], "day", nowMs);
    expect(dayEmpty.currentTotal).toBe(0);
    expect(dayEmpty.previousTotal).toBe(0);
    expect(dayEmpty.forecastTotal).toBe(0);
    expect(dayEmpty.delta).toBe(0);
    expect(dayEmpty.maxValue).toBe(1);

    const weekEmpty = buildActivitySeries([], "week", nowMs);
    expect(weekEmpty.currentTotal).toBe(0);
    expect(weekEmpty.previousTotal).toBe(0);
    expect(weekEmpty.forecastTotal).toBe(0);
    expect(weekEmpty.maxValue).toBe(1);
  });
});

describe("filterCommitsByHarness & popover window helper", () => {
  test("filters commits by explicit slug map and harness slug prefix", () => {
    const ts = new Date(2026, 11, 3, 10, 0, 0, 0).toISOString();
    const commits = [
      makeCommit("aaaaaaa1", ts, ["antigravity-23ff7628"]),
      makeCommit("bbbbbbb2", ts, ["huma-4f91a2/claude-r2-parallel"]),
      makeCommit("ccccccc3", ts, ["custom-slug-99"]),
    ];
    const map = new Map<string, HarnessType>([["custom-slug-99", "codex"]]);

    expect(filterCommitsByHarness(commits, "all", map).length).toBe(3);
    expect(filterCommitsByHarness(commits, "antigravity", map).map((c) => c.shortSha)).toEqual([
      "aaaaaaa",
    ]);
    expect(filterCommitsByHarness(commits, "claude-code", map).map((c) => c.shortSha)).toEqual([
      "bbbbbbb",
    ]);
    expect(filterCommitsByHarness(commits, "codex", map).map((c) => c.shortSha)).toEqual([
      "ccccccc",
    ]);
    expect(filterCommitsByHarness(commits, "pi", map)).toEqual([]);
  });

  test("matches commits via Huma-Session trailer when sessionsTouched is empty", () => {
    const ts = new Date(2026, 11, 3, 10, 0, 0, 0).toISOString();
    const trailerByPrefix: GitLogEntry = {
      ...makeCommit("ddddddd4", ts, []),
      trailers: { "Huma-Session": "codex-auth-refactor" },
    };
    const trailerByMap: GitLogEntry = {
      ...makeCommit("eeeeeee5", ts, []),
      trailers: { "Huma-Session": "proj-1/custom-slug-77" },
    };
    const map = new Map<string, HarnessType>([["custom-slug-77", "claude-code"]]);

    expect(
      filterCommitsByHarness([trailerByPrefix, trailerByMap], "codex", map).map(
        (c) => c.shortSha,
      ),
    ).toEqual(["ddddddd"]);
    expect(
      filterCommitsByHarness([trailerByPrefix, trailerByMap], "claude-code", map).map(
        (c) => c.shortSha,
      ),
    ).toEqual(["eeeeeee"]);
  });

  test("isPopoverWindow returns false safely in non-browser clean-runner environment", () => {
    expect(isPopoverWindow()).toBe(false);
  });
});
