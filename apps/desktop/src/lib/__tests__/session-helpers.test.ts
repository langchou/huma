import { describe, expect, test } from "bun:test";
import {
  normalizeSessionTimelineCommit,
  parseSessionTouchedEntry,
} from "../session-helpers.ts";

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
