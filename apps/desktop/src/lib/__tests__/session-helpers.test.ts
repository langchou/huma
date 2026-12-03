import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { TRANSLATIONS } from "../i18n.ts";
import { __resetDemoStateForTests, humaApi } from "../ipc.ts";
import {
  isEnterpriseServerRemote,
  isQuotaSupportedRemote,
  supportsModeAMaintenance,
} from "../quota-helpers.ts";
import {
  buildSessionHeadTree,
  countRedactedMirrors,
  countSessionHeads,
  flattenSessionHeadTree,
  formatHeadLabel,
  hasUnhydratedHeads,
  normalizeSessionTimelineCommit,
  parseSessionTouchedEntry,
  resolveActiveHead,
} from "../session-helpers.ts";
import type { SessionHeadSummary } from "../types.ts";

function makeHead(overrides: Partial<SessionHeadSummary> & { headId: string }): SessionHeadSummary {
  return {
    sessionId: "0195a8f0-1122-7c00-8001-000000000001",
    ownerDeviceId: "MacBook-Pro",
    harness: "antigravity",
    status: "active",
    turnCount: 10,
    artifactCount: 1,
    hasNativeMirror: true,
    nativeMirrorHydrated: true,
    nativeMirrorRedacted: false,
    updatedAt: "2026-12-03T10:00:00Z",
    ...overrides,
  };
}

describe("parseSessionTouchedEntry", () => {
  test("splits <projectFingerprint>/<sessionSlug> without doubling prefix", () => {
    expect(parseSessionTouchedEntry("proj-abc123/fix-login-flow", "other-proj")).toEqual({
      projectFingerprint: "proj-abc123",
      sessionSlug: "fix-login-flow",
    });
  });

  test("falls back to provided projectFingerprint for bare slug", () => {
    expect(parseSessionTouchedEntry("fix-login-flow", "proj-abc123")).toEqual({
      projectFingerprint: "proj-abc123",
      sessionSlug: "fix-login-flow",
    });
  });
});

describe("normalizeSessionTimelineCommit", () => {
  const labels = {
    conflictResolved: "Conflict Resolved",
    snapshotBadge: "Snapshot",
  };

  test("derives isMerge, branch, Huma-Device trailer, and conflict strategy from backend GitLogEntry", () => {
    const normalized = normalizeSessionTimelineCommit(
      {
        sha: "abcdef1234567890",
        shortSha: "abcdef1",
        parents: ["1111111", "2222222"],
        authoredAt: "2026-12-02T10:00:00Z",
        authorName: "Alice",
        branches: ["device/macbook-pro", "main"],
        trailers: { "Huma-Device": "macbook-pro" },
        subject: "Merge branch 'device/macbook-pro'",
      },
      labels,
    );

    expect(normalized.isMerge).toBe(true);
    expect(normalized.branch).toBe("device/macbook-pro");
    expect(normalized.device).toBe("macbook-pro");
    expect(normalized.strategy).toBe("Conflict Resolved");
  });

  test("falls back cleanly to main, authorName, and Snapshot for single-parent commit", () => {
    const normalized = normalizeSessionTimelineCommit(
      {
        sha: "1234567890abcdef",
        shortSha: "1234567",
        parents: ["0000000"],
        authoredAt: "2026-12-02T09:00:00Z",
        authorName: "Bob",
        subject: "huma snapshot",
      },
      labels,
    );

    expect(normalized.isMerge).toBe(false);
    expect(normalized.branch).toBe("main");
    expect(normalized.device).toBe("Bob");
    expect(normalized.strategy).toBe("Snapshot");
  });
});

describe("v2 multi-head lineage tree helpers", () => {
  test("builds cross-device + cross-agent fork tree (Antigravity -> Claude Code -> Codex)", () => {
    const root = makeHead({
      headId: "head-root",
      harness: "antigravity",
      ownerDeviceId: "MacBook-Pro",
      turnCount: 40,
      updatedAt: "2026-12-03T12:00:00Z",
    });
    const claudeFork = makeHead({
      headId: "head-claude",
      harness: "claude-code",
      ownerDeviceId: "Mac-Studio",
      forkedFromHeadId: "head-root",
      turnCount: 16,
      nativeMirrorHydrated: false,
      updatedAt: "2026-12-03T11:30:00Z",
    });
    const codexSubFork = makeHead({
      headId: "head-codex",
      harness: "codex",
      ownerDeviceId: "Mac-Studio",
      forkedFromHeadId: "head-claude",
      turnCount: 5,
      nativeMirrorHydrated: false,
      nativeMirrorRedacted: true,
      updatedAt: "2026-12-03T11:45:00Z",
    });

    const tree = buildSessionHeadTree([codexSubFork, claudeFork, root]);
    expect(tree.length).toBe(1);
    expect(tree[0].head.headId).toBe("head-root");
    expect(tree[0].depth).toBe(0);
    expect(tree[0].isRoot).toBe(true);
    expect(tree[0].children.length).toBe(1);

    const child = tree[0].children[0];
    expect(child.head.headId).toBe("head-claude");
    expect(child.depth).toBe(1);
    expect(child.isCrossHarnessFork).toBe(true);
    expect(child.isCrossDeviceFork).toBe(true);
    expect(child.children.length).toBe(1);

    const grandChild = child.children[0];
    expect(grandChild.head.headId).toBe("head-codex");
    expect(grandChild.depth).toBe(2);
    expect(grandChild.isCrossHarnessFork).toBe(true);
    expect(grandChild.isCrossDeviceFork).toBe(false);

    const flat = flattenSessionHeadTree(tree);
    expect(flat.map((n) => `${n.head.headId}@${n.depth}`)).toEqual([
      "head-root@0",
      "head-claude@1",
      "head-codex@2",
    ]);
  });

  test("handles legacy empty, single-head, dangling parent, and cyclic head graphs safely", () => {
    expect(buildSessionHeadTree(undefined)).toEqual([]);
    expect(buildSessionHeadTree([])).toEqual([]);

    const single = [makeHead({ headId: "solo" })];
    const singleTree = buildSessionHeadTree(single);
    expect(singleTree.length).toBe(1);
    expect(singleTree[0].isRoot).toBe(true);

    // Dangling parent reference promotes cleanly to root
    const dangling = [
      makeHead({ headId: "orphan", forkedFromHeadId: "does-not-exist" }),
    ];
    expect(buildSessionHeadTree(dangling).length).toBe(1);

    // Cycle A <-> B terminates cleanly with both nodes emitted
    const cycleA = makeHead({ headId: "a", forkedFromHeadId: "b", updatedAt: "2026-12-03T12:00:00Z" });
    const cycleB = makeHead({ headId: "b", forkedFromHeadId: "a", updatedAt: "2026-12-03T11:00:00Z" });
    const cycleFlat = flattenSessionHeadTree(buildSessionHeadTree([cycleA, cycleB]));
    expect(cycleFlat.length).toBe(2);
    expect(new Set(cycleFlat.map((n) => n.head.headId))).toEqual(new Set(["a", "b"]));
  });

  test("counts heads, detects unhydrated vs DLP-stripped mirrors, formats labels, and resolves active head", () => {
    // Legacy single-head row without v2 fields defaults to 1 head & hydrated
    expect(countSessionHeads({})).toBe(1);
    expect(countSessionHeads({ headCount: 3 })).toBe(3);
    expect(countSessionHeads({ heads: [makeHead({ headId: "h1" }), makeHead({ headId: "h2" })] })).toBe(2);

    // DLP-stripped mirror does NOT count as needing cloud hydration
    const strippedOnly = [
      makeHead({
        headId: "h-strip",
        hasNativeMirror: true,
        nativeMirrorHydrated: false,
        nativeMirrorRedacted: true,
      }),
    ];
    expect(hasUnhydratedHeads(strippedOnly)).toBe(false);
    expect(countRedactedMirrors(strippedOnly)).toBe(1);

    const lazyCloud = [
      makeHead({
        headId: "h-lazy",
        hasNativeMirror: true,
        nativeMirrorHydrated: false,
        nativeMirrorRedacted: false,
      }),
    ];
    expect(hasUnhydratedHeads(lazyCloud)).toBe(true);
    expect(hasUnhydratedHeads({ hasUnhydratedMirror: true })).toBe(true);
    expect(hasUnhydratedHeads({ hasUnhydratedMirror: false })).toBe(false);

    expect(
      formatHeadLabel(
        makeHead({ headId: "h1", harness: "claude-code", ownerDeviceId: "Mac-Studio" }),
        "Claude Code",
      ),
    ).toBe("Claude Code · Mac-Studio");

    const h1 = makeHead({ headId: "h1" });
    const h2 = makeHead({ headId: "h2" });
    expect(resolveActiveHead({ activeHeadId: "h2", heads: [h1, h2] })?.headId).toBe("h2");
    expect(resolveActiveHead({ activeHeadId: "h2", heads: [h1, h2] }, "h1")?.headId).toBe("h1");
    expect(resolveActiveHead({ heads: [h1, h2] }, "missing")?.headId).toBe("h1");
  });
});

describe("v2 IPC contract, zero-CLI removal, Enterprise remotes, Compact/GC & i18n parity", () => {
  beforeEach(() => {
    __resetDemoStateForTests();
  });

  afterEach(() => {
    __resetDemoStateForTests();
  });

  test("removes installBundledCli per ADR-3 and exposes all 9 new v2 IPC commands", async () => {
    expect("installBundledCli" in humaApi).toBe(false);

    const boot = await humaApi.getAppBootstrap();
    expect(boot.v2Engine).toBe(true);

    // FTS5 search
    const hits = await humaApi.searchSessions({ query: "FastCDC" });
    expect(hits.sessionHits.length).toBeGreaterThan(0);

    // DLP audit query
    const dlp = await humaApi.getDlpAudit();
    expect(dlp.length).toBeGreaterThan(0);

    // Lazy hydration
    const hydrated = await humaApi.hydrateHead({
      sessionId: "0195a8f0-1122-7c00-8001-000000000001",
      headId: "head-pc2-claude",
    });
    expect(hydrated.hydrated).toBe(true);
    expect(hydrated.chunksDownloaded).toBeGreaterThan(0);

    // Synthesize heads
    const synth = await humaApi.synthesizeHeads({
      sessionId: "0195a8f0-1122-7c00-8001-000000000001",
      sourceHeadIds: ["head-pc1-antigravity", "head-pc2-claude"],
      summary: "Combine multi-device work",
    });
    expect(synth.newHeadId).toContain("head-synth-");
    expect(synth.turnHash.length).toBeGreaterThan(0);

    // v1 -> v2 migration status & execution
    const migStatus = await humaApi.getV1MigrationStatus();
    expect(migStatus.v1RepoExists).toBe(true);
    const migReport = await humaApi.runV1Migration();
    expect(migReport.v1Untouched).toBe(true);
    expect(migReport.sessionsMigrated).toBeGreaterThan(0);

    // Export to Git layout
    const exported = await humaApi.exportGitLayout({ outDir: "/tmp/huma-git-export" });
    expect(exported.sessionsExported).toBeGreaterThan(0);
    expect(exported.outDir).toBe("/tmp/huma-git-export");

    // Mode A Explicit Compact & 7-day GC (dry-run does not mutate, live executes cleanly)
    const compactDry = await humaApi.compactRemote({ remoteName: "origin", dryRun: true });
    expect(compactDry.dryRun).toBe(true);
    expect(compactDry.walSegmentsCompacted).toBeGreaterThan(0);

    const gcDry = await humaApi.gcRemote({ remoteName: "origin", dryRun: true, graceDays: 7 });
    expect(gcDry.dryRun).toBe(true);
    expect(gcDry.skippedWithinGrace).toBeGreaterThan(0);

    const compactLive = await humaApi.compactRemote({ remoteName: "origin", dryRun: false });
    expect(compactLive.dryRun).toBe(false);

    const gcLive = await humaApi.gcRemote({ remoteName: "origin", dryRun: false, graceDays: 7 });
    expect(gcLive.dryRun).toBe(false);
  });

  test("supports Enterprise huma-server and Aliyun OSS remotes with hydrationMode & encTier", async () => {
    expect(isQuotaSupportedRemote({ kind: "oss", providerHint: "oss" })).toBe(true);
    expect(isQuotaSupportedRemote({ kind: "huma-server", providerHint: "huma-server" })).toBe(true);
    expect(
      isEnterpriseServerRemote({
        kind: "huma-server",
        providerHint: "huma-server",
        url: "https://huma.corp.example",
      }),
    ).toBe(true);
    expect(
      supportsModeAMaintenance({
        kind: "huma-server",
        providerHint: "huma-server",
        url: "https://huma.corp.example",
      }),
    ).toBe(false);
    expect(
      supportsModeAMaintenance({
        kind: "oss",
        providerHint: "oss",
        url: "oss://huma-bucket/v2",
      }),
    ).toBe(true);

    const ent = await humaApi.upsertRemote({
      name: "corp-server",
      mode: "add",
      provider: "huma-server",
      url: "https://huma.corp.example",
      bearerToken: "huma_ent_test_token",
      hydrationMode: "on-demand",
      encTier: "enterprise-kms",
    });
    expect(ent.kind).toBe("huma-server");
    expect(ent.hydrationMode).toBe("on-demand");
    expect(ent.encTier).toBe("enterprise-kms");
    await humaApi.removeRemote("corp-server");
  });

  test("maintains 100% key parity between en and zh-CN translation bundles", () => {
    const collectKeys = (obj: Record<string, unknown>, prefix = ""): string[] => {
      const keys: string[] = [];
      for (const [k, v] of Object.entries(obj)) {
        const path = prefix ? `${prefix}.${k}` : k;
        if (v && typeof v === "object" && !Array.isArray(v)) {
          keys.push(...collectKeys(v as Record<string, unknown>, path));
        } else {
          keys.push(path);
        }
      }
      return keys.sort();
    };

    const enKeys = collectKeys(TRANSLATIONS.en as unknown as Record<string, unknown>);
    const zhKeys = collectKeys(TRANSLATIONS["zh-CN"] as unknown as Record<string, unknown>);
    expect(zhKeys).toEqual(enKeys);
  });
});
