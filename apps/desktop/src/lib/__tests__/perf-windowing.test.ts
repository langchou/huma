import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
  buildUnifiedSessions,
  computeSessionRowGeometry,
  hasRowExtraBadges,
  SESSION_ROW_GAP,
} from "../../views/SessionsView.tsx";
import { computeScrollTopForIndex, computeVisibleWindow } from "../list-window.ts";
import type { HarnessType, ListSessionsResult, LiveSessionStatus, SessionSummary } from "../types.ts";

describe("computeVisibleWindow — virtualized list windowing", () => {
  test("handles empty list cleanly with zero range and zero spacers", () => {
    const win = computeVisibleWindow({
      totalCount: 0,
      scrollTop: 0,
      viewportHeight: 600,
      itemHeight: 100,
      overscan: 8,
    });
    expect(win).toEqual({
      startIndex: 0,
      endIndex: 0,
      topSpacerHeight: 0,
      bottomSpacerHeight: 0,
      totalHeight: 0,
    });
  });

  test("renders entire list without spacers when totalCount is smaller than viewport window", () => {
    const win = computeVisibleWindow({
      totalCount: 12,
      scrollTop: 0,
      viewportHeight: 800,
      itemHeight: 100,
      overscan: 8,
    });
    expect(win.startIndex).toBe(0);
    expect(win.endIndex).toBe(12);
    expect(win.topSpacerHeight).toBe(0);
    expect(win.bottomSpacerHeight).toBe(0);
    expect(win.totalHeight).toBe(1200);
  });

  test("slices middle of 5,000 items accurately with overscan and exact spacer invariant", () => {
    const itemHeight = 100;
    const totalCount = 5_000;
    const win = computeVisibleWindow({
      totalCount,
      scrollTop: 250_050, // halfway through item 2500
      viewportHeight: 700,
      itemHeight,
      overscan: 8,
    });

    // Visible range is [2500, 2508), with overscan 8 => [2492, 2516)
    expect(win.startIndex).toBe(2492);
    expect(win.endIndex).toBe(2516);
    expect(win.endIndex - win.startIndex).toBe(24);
    expect(win.topSpacerHeight).toBe(249_200);
    expect(win.bottomSpacerHeight).toBe((totalCount - 2516) * itemHeight);
    expect(win.totalHeight).toBe(500_000);

    // Exact scroll height invariant
    const renderedHeight = (win.endIndex - win.startIndex) * itemHeight;
    expect(win.topSpacerHeight + renderedHeight + win.bottomSpacerHeight).toBe(win.totalHeight);
  });

  test("clamps end of list and negative elastic overscroll cleanly", () => {
    const endWin = computeVisibleWindow({
      totalCount: 5_000,
      scrollTop: 999_999,
      viewportHeight: 700,
      itemHeight: 100,
      overscan: 8,
    });
    expect(endWin.endIndex).toBe(5_000);
    expect(endWin.startIndex).toBe(4_985);
    expect(endWin.bottomSpacerHeight).toBe(0);
    expect(endWin.topSpacerHeight).toBe(498_500);

    const bounceTopWin = computeVisibleWindow({
      totalCount: 5_000,
      scrollTop: -120,
      viewportHeight: 700,
      itemHeight: 100,
      overscan: 8,
    });
    expect(bounceTopWin.startIndex).toBe(0);
    expect(bounceTopWin.endIndex).toBe(15);
    expect(bounceTopWin.topSpacerHeight).toBe(0);
  });

  test("falls back safely when viewportHeight === 0 (initial mount / headless tests)", () => {
    const bigWin = computeVisibleWindow({
      totalCount: 1_000,
      scrollTop: 0,
      viewportHeight: 0,
      itemHeight: 100,
      overscan: 8,
    });
    expect(bigWin.startIndex).toBe(0);
    expect(bigWin.endIndex).toBe(40);
    expect(bigWin.topSpacerHeight).toBe(0);
    expect(bigWin.bottomSpacerHeight).toBe(96_000);
    expect(bigWin.totalHeight).toBe(100_000);

    const smallWin = computeVisibleWindow({
      totalCount: 18,
      scrollTop: 0,
      viewportHeight: 0,
      itemHeight: 100,
      overscan: 8,
    });
    expect(smallWin.startIndex).toBe(0);
    expect(smallWin.endIndex).toBe(18);
    expect(smallWin.bottomSpacerHeight).toBe(0);
  });

  test("computeScrollTopForIndex returns null when already visible and centers offscreen items", () => {
    // Already visible
    expect(
      computeScrollTopForIndex({
        index: 3,
        totalCount: 500,
        scrollTop: 100,
        viewportHeight: 600,
        itemHeight: 100,
      }),
    ).toBeNull();

    // Far below viewport => centered nicely
    expect(
      computeScrollTopForIndex({
        index: 250,
        totalCount: 500,
        scrollTop: 0,
        viewportHeight: 600,
        itemHeight: 100,
      }),
    ).toBe(24_750);

    // Viewport not measured yet => null
    expect(
      computeScrollTopForIndex({
        index: 50,
        totalCount: 500,
        scrollTop: 0,
        viewportHeight: 0,
        itemHeight: 100,
      }),
    ).toBeNull();
  });
});

describe("buildUnifiedSessions — precomputed updatedAtMs sorting accuracy & performance", () => {
  function makeSyntheticSessionsPayload(totalCount: number): ListSessionsResult {
    const harnesses: HarnessType[] = ["claude-code", "codex", "antigravity", "cursor", "opencode"];
    const baseMs = Date.UTC(2026, 0, 1, 0, 0, 0);
    const trackedCount = Math.floor(totalCount * 0.9);
    const untrackedCount = totalCount - trackedCount;

    const sessions: SessionSummary[] = [];
    for (let i = 0; i < trackedCount; i += 1) {
      // Deterministic pseudo-random scramble so sorting performs real work
      const scrambledStep = (i * 7919 + 104_729) % totalCount;
      const tsIso =
        i === 0 ? "invalid-date" : new Date(baseMs + scrambledStep * 60_000).toISOString();
      const harness = harnesses[i % harnesses.length];
      sessions.push({
        projectFingerprint: `proj-${i % 25}`,
        projectName: `/Users/dev/workspace/project-${i % 25}`,
        sessionId: `sess-${i}`,
        turnCount: (i % 80) + 1,
        artifactCount: 0,
        mergeCount: i % 5,
        lastTurnAt: i % 3 === 0 ? null : tsIso,
        meta: {
          schemaVersion: 2,
          id: `sess-${i}`,
          slug: `session-${i}`,
          title: `Synthetic session #${i}`,
          sourceHarness: harness,
          sourceConversationId: `conv-${i}`,
          sourceDevice: "mac-studio",
          codeCommitSha: null,
          codeBranch: "main",
          tags: [],
          createdAt: tsIso,
          updatedAt: tsIso,
        },
      });
    }

    const untrackedLiveSessions: LiveSessionStatus[] = [];
    for (let j = 0; j < untrackedCount; j += 1) {
      const scrambledStep = ((trackedCount + j) * 7919 + 104_729) % totalCount;
      const tsIso = new Date(baseMs + scrambledStep * 60_000).toISOString();
      const harness = harnesses[j % harnesses.length];
      untrackedLiveSessions.push({
        projectFingerprint: `proj-${j % 25}`,
        projectName: `/Users/dev/workspace/project-${j % 25}`,
        syncState: "untracked",
        trackedSlug: null,
        trackedTurnCount: 0,
        trackedUpdatedAt: null,
        summary: {
          harness,
          conversationId: `untracked-conv-${j}-abcdef01`,
          title: `Live untracked #${j}`,
          projectPath: `/Users/dev/workspace/project-${j % 25}`,
          workspacePaths: [],
          updatedAt: tsIso,
          stepCount: (j % 20) + 1,
          hasTranscript: true,
        },
      });
    }

    return {
      projects: [],
      sessions,
      liveSessions: [],
      untrackedLiveSessions,
    };
  }

  test("sorts 2,000 synthetic sessions accurately in descending chronological order under 50ms", () => {
    const payload = makeSyntheticSessionsPayload(2_000);

    // Warm JIT minimally on a tiny input before measuring the 2,000-row run
    buildUnifiedSessions({
      projects: [],
      sessions: payload.sessions.slice(0, 5),
      liveSessions: [],
      untrackedLiveSessions: [],
    });

    const t0 = performance.now();
    const rows = buildUnifiedSessions(payload);
    const elapsedMs = performance.now() - t0;

    expect(rows.length).toBe(2_000);
    expect(elapsedMs).toBeLessThan(50);

    // Monotonically non-increasing by precomputed updatedAtMs
    for (let i = 1; i < rows.length; i += 1) {
      expect(rows[i - 1].updatedAtMs).toBeGreaterThanOrEqual(rows[i].updatedAtMs);
    }

    // Invalid date entry maps safely to 0 and settles at the tail
    const last = rows[rows.length - 1];
    expect(last.updatedAtMs).toBe(0);
    expect(last.slug).toBe("session-0");

    // First entry has the newest timestamp
    expect(rows[0].updatedAtMs).toBeGreaterThan(Date.UTC(2026, 0, 1));
  });

  test("produces 100% unique row keys even when 9+ sessions share identical (projectFingerprint, slug) or colliding IDs", () => {
    const baseMs = Date.UTC(2026, 1, 1, 0, 0, 0);
    const makeTracked = (
      idx: number,
      overrides: {
        projectFingerprint: string;
        slug: string;
        sessionId: string;
        metaId?: string;
      },
    ): SessionSummary => {
      const ts = new Date(baseMs + idx * 60_000).toISOString();
      return {
        projectFingerprint: overrides.projectFingerprint,
        projectName: `/Users/dev/${overrides.projectFingerprint}`,
        sessionId: overrides.sessionId,
        turnCount: idx + 1,
        artifactCount: 0,
        mergeCount: 0,
        lastTurnAt: ts,
        meta: {
          schemaVersion: 2,
          id: overrides.metaId ?? overrides.sessionId,
          slug: overrides.slug,
          title: `Session #${idx}`,
          sourceHarness: "codex",
          sourceConversationId: `conv-${idx}`,
          sourceDevice: "mac-studio",
          codeCommitSha: null,
          codeBranch: "main",
          tags: [],
          createdAt: ts,
          updatedAt: ts,
        },
      };
    };

    const sessions: SessionSummary[] = [];
    // 9 sessions sharing identical (projectFingerprint, meta.slug) with distinct sessionIds
    for (let i = 0; i < 9; i += 1) {
      sessions.push(
        makeTracked(i, {
          projectFingerprint: "proj-shared",
          slug: "duplicate-slug",
          sessionId: `sid-unique-${i}`,
        }),
      );
    }
    // 3 sessions with empty sessionId & meta.id sharing the same (projectFingerprint, slug)
    for (let i = 0; i < 3; i += 1) {
      sessions.push(
        makeTracked(20 + i, {
          projectFingerprint: "proj-no-id",
          slug: "missing-id-slug",
          sessionId: "",
          metaId: "",
        }),
      );
    }
    // 2 sessions colliding on the exact same sessionId
    for (let i = 0; i < 2; i += 1) {
      sessions.push(
        makeTracked(40 + i, {
          projectFingerprint: "proj-dup-id",
          slug: "dup-id-slug",
          sessionId: "same-session-id",
        }),
      );
    }

    const untrackedLiveSessions: LiveSessionStatus[] = [0, 1].map((i) => ({
      projectFingerprint: "proj-live",
      projectName: "/Users/dev/proj-live",
      syncState: "untracked",
      trackedSlug: null,
      trackedTurnCount: 0,
      trackedUpdatedAt: null,
      summary: {
        harness: "claude-code",
        conversationId: "dup-live-conv-id",
        title: `Live duplicate #${i}`,
        projectPath: "/Users/dev/proj-live",
        workspacePaths: [],
        updatedAt: new Date(baseMs + (60 + i) * 60_000).toISOString(),
        stepCount: 3,
        hasTranscript: true,
      },
    }));

    const rows = buildUnifiedSessions({
      projects: [],
      sessions,
      liveSessions: [
        {
          projectFingerprint: "proj-shared",
          projectName: "/Users/dev/proj-shared",
          syncState: "modified",
          trackedSlug: "duplicate-slug",
          trackedTurnCount: 2,
          trackedUpdatedAt: new Date(baseMs).toISOString(),
          summary: {
            harness: "codex",
            conversationId: "conv-0",
            title: "Session #0",
            projectPath: "/Users/dev/proj-shared",
            workspacePaths: [],
            updatedAt: new Date(baseMs).toISOString(),
            stepCount: 2,
            hasTranscript: true,
          },
        },
      ],
      untrackedLiveSessions,
    });

    expect(rows).toHaveLength(16);
    const keys = rows.map((r) => r.key);
    expect(new Set(keys).size).toBe(rows.length);

    // Tracked sessions with sessionId get canonical session:<id> keys and preserve liveBySlug syncState
    const sharedSlugRows = rows.filter((r) => r.slug === "duplicate-slug");
    expect(sharedSlugRows).toHaveLength(9);
    for (const r of sharedSlugRows) {
      expect(r.key).toBe(`session:${r.sessionId}`);
      expect(r.state).toBe("modified");
    }

    // Missing-ID and colliding-ID entries get deterministic #2 / #3 disambiguation suffixes
    const noIdKeys = rows.filter((r) => r.slug === "missing-id-slug").map((r) => r.key);
    expect(noIdKeys.sort()).toEqual([
      "proj-no-id/missing-id-slug",
      "proj-no-id/missing-id-slug#2",
      "proj-no-id/missing-id-slug#3",
    ]);

    const dupIdKeys = rows.filter((r) => r.slug === "dup-id-slug").map((r) => r.key);
    expect(dupIdKeys.sort()).toEqual(["session:same-session-id", "session:same-session-id#2"]);

    const liveKeys = rows.filter((r) => r.isUntrackedLive).map((r) => r.key);
    expect(liveKeys.sort()).toEqual([
      "live:proj-live/dup-live-conv-id",
      "live:proj-live/dup-live-conv-id#2",
    ]);
  });
});

describe("hasRowExtraBadges & computeSessionRowGeometry — deterministic fixed row heights", () => {
  const baseRow = {
    isCrossDevice: false,
    primaryRemoteDevice: null as string | null,
    headCount: 1,
    dlpRedactionsCount: 0,
    hasUnhydratedMirror: false,
  };

  test("hasRowExtraBadges detects every secondary badge condition accurately", () => {
    expect(hasRowExtraBadges(baseRow)).toBe(false);
    expect(hasRowExtraBadges({ ...baseRow, isCrossDevice: true, primaryRemoteDevice: null })).toBe(
      false,
    );
    expect(
      hasRowExtraBadges({ ...baseRow, isCrossDevice: true, primaryRemoteDevice: "mac-studio" }),
    ).toBe(true);
    expect(hasRowExtraBadges({ ...baseRow, headCount: 2 })).toBe(true);
    expect(hasRowExtraBadges({ ...baseRow, dlpRedactionsCount: 3 })).toBe(true);
    expect(hasRowExtraBadges({ ...baseRow, hasUnhydratedMirror: true })).toBe(true);
  });

  test("computeSessionRowGeometry returns deterministic heights with strict rowPitch > rowHeight invariant", () => {
    const cases = [
      { hasAnyBadgeRow: false, hasSearchQuery: false, expectedHeight: 96, expectedPitch: 100 },
      { hasAnyBadgeRow: true, hasSearchQuery: false, expectedHeight: 118, expectedPitch: 122 },
      { hasAnyBadgeRow: false, hasSearchQuery: true, expectedHeight: 118, expectedPitch: 122 },
      { hasAnyBadgeRow: true, hasSearchQuery: true, expectedHeight: 140, expectedPitch: 144 },
    ] as const;

    for (const c of cases) {
      const geo = computeSessionRowGeometry({
        hasAnyBadgeRow: c.hasAnyBadgeRow,
        hasSearchQuery: c.hasSearchQuery,
      });
      expect(geo).toEqual({
        rowHeight: c.expectedHeight,
        rowPitch: c.expectedPitch,
        gap: SESSION_ROW_GAP,
      });
      expect(geo.rowPitch).toBeGreaterThan(geo.rowHeight);
      expect(geo.rowPitch - geo.rowHeight).toBe(SESSION_ROW_GAP);
      // Calling repeatedly is 100% deterministic
      expect(
        computeSessionRowGeometry({
          hasAnyBadgeRow: c.hasAnyBadgeRow,
          hasSearchQuery: c.hasSearchQuery,
        }),
      ).toEqual(geo);
    }
  });
});

describe("Frontend performance contracts — SWR popover cache, windowed list & IPC deduplication", () => {
  test("TrayPopoverApp implements per-harness heatmap SWR cache and 30s bootstrap/harness TTL reuse", () => {
    const popoverTsx = readFileSync(
      resolve(import.meta.dir, "../../popover/TrayPopoverApp.tsx"),
      "utf-8",
    );

    // Per-harness heatmap SWR cache populated on resolve & read synchronously on switch
    expect(popoverTsx).toContain(
      "heatmapCacheRef = useRef<Map<string, ActivityHeatmapReport>>(new Map())",
    );
    expect(popoverTsx).toContain("heatmapCacheRef.current.set(harness, report)");
    expect(popoverTsx).toContain("const cached = heatmapCacheRef.current.get(next)");
    expect(popoverTsx).toContain("setHeatmapReport(cached)");

    // 30_000ms TTL cache for bootstrap & harnesses, invalidated immediately on harnesses:changed
    expect(popoverTsx).toContain("30_000");
    expect(popoverTsx).toContain("bootstrapCacheRef");
    expect(popoverTsx).toContain("harnessesCacheRef");
    expect(popoverTsx).toContain("harnessesCacheRef.current = null;");
    expect(popoverTsx).toContain("bootstrapFresh");
  });

  test("SessionsView uses transform-positioned VirtualizedSessionList, scroll-anchor disabled CSS, React.memo rows, and numeric updatedAtMs sort", () => {
    const sessionsTsx = readFileSync(
      resolve(import.meta.dir, "../../views/SessionsView.tsx"),
      "utf-8",
    );
    const appCss = readFileSync(resolve(import.meta.dir, "../../styles/app.css"), "utf-8");

    // Transform-based virtualization isolated inside React.memo VirtualizedSessionList
    expect(sessionsTsx).toContain("computeVisibleWindow");
    expect(sessionsTsx).toContain("const VirtualizedSessionList = React.memo(");
    expect(sessionsTsx).toContain("sessions-list-canvas");
    expect(sessionsTsx).toContain("sessions-list-item");
    expect(sessionsTsx).toContain("translate3d");
    expect(sessionsTsx).toContain("const SessionListRow = React.memo(");
    expect(sessionsTsx).toContain("rows.sort((a, b) => b.updatedAtMs - a.updatedAtMs)");

    // No in-flow spacer divs, no coarse scroll bucket gating, no smooth-scroll desync
    expect(sessionsTsx).not.toContain("topSpacerHeight");
    expect(sessionsTsx).not.toContain("bottomSpacerHeight");
    expect(sessionsTsx).not.toContain("sessions-list-spacer");
    expect(sessionsTsx).not.toContain("lastScrollBucketRef");
    expect(sessionsTsx).not.toContain('behavior: "smooth"');
    expect(sessionsTsx).not.toContain('Date.parse(b.updatedAt || "0") - Date.parse(a.updatedAt || "0")');

    // CSS disables WebKit/Blink scroll anchoring and contains overscroll on .sessions-list-pane
    const paneStart = appCss.indexOf(".sessions-list-pane {");
    const paneEnd = appCss.indexOf("}", paneStart);
    expect(paneStart).toBeGreaterThan(-1);
    const paneRule = appCss.slice(paneStart, paneEnd);
    expect(paneRule).toContain("overflow-anchor: none;");
    expect(paneRule).toContain("overscroll-behavior: contain;");
    expect(paneRule).not.toContain("display: flex");
    expect(paneRule).not.toContain("gap: 4px");

    expect(appCss).toContain(".sessions-list-canvas {");
    expect(appCss).toContain(".sessions-list-item {");
    expect(appCss).toContain("contain: layout style paint;");

    // Compact row pills preserve descender clearance (avoid line-height: 1 clipping y/j/g/p/q)
    const badgesPillStart = appCss.indexOf(".session-row-badges .pill {");
    const badgesPillEnd = appCss.indexOf("}", badgesPillStart);
    expect(badgesPillStart).toBeGreaterThan(-1);
    const badgesPillRule = appCss.slice(badgesPillStart, badgesPillEnd);
    expect(badgesPillRule).toContain("line-height: 1.35;");
    expect(badgesPillRule).not.toContain("line-height: 1;");
  });

  test("App.tsx deduplicates concurrent refreshGitAndSessions waves and caches detectHarnesses", () => {
    const appTsx = readFileSync(resolve(import.meta.dir, "../../App.tsx"), "utf-8");

    expect(appTsx).toContain("inFlightRefreshRef");
    expect(appTsx).toContain("inFlightRefreshRef.current.get(includeLive)");
    expect(appTsx).toContain("harnessesCacheRef");
    expect(appTsx).toContain("inFlightHarnessesRef");
    expect(appTsx).toContain("fetchHarnesses");
    expect(appTsx).toContain("harnessesCacheRef.current = null;");
  });
});
