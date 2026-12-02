import type { SessionCommitEntry } from "./types.ts";

export interface ParsedSessionTouched {
  projectFingerprint: string;
  sessionSlug: string;
}

/**
 * Splits a `GitLogEntry.sessionsTouched` entry (`"<projectFingerprint>/<sessionSlug>"`)
 * cleanly so jumping to a session from Commit History never doubles the project prefix.
 */
export function parseSessionTouchedEntry(
  entry: string,
  fallbackProjectFingerprint = "",
): ParsedSessionTouched {
  const trimmed = entry.trim();
  const slashIdx = trimmed.indexOf("/");
  if (slashIdx > 0 && slashIdx < trimmed.length - 1) {
    return {
      projectFingerprint: trimmed.slice(0, slashIdx),
      sessionSlug: trimmed.slice(slashIdx + 1),
    };
  }
  return {
    projectFingerprint: fallbackProjectFingerprint,
    sessionSlug: trimmed,
  };
}

export interface NormalizedTimelineCommit {
  id: string;
  shortSha: string;
  sha: string;
  isMerge: boolean;
  branch: string;
  time: string;
  device: string;
  subject: string;
  turnsDelta?: string;
  strategy: string;
}

/**
 * Normalizes a backend `GitLogEntry` / `SessionCommitEntry` into a display-ready
 * session timeline item, deriving `isMerge`, branch, device trailer, and strategy badge.
 */
export function normalizeSessionTimelineCommit(
  c: SessionCommitEntry,
  labels: { conflictResolved: string; snapshotBadge: string },
): NormalizedTimelineCommit {
  const isMerge = Boolean(c.isMerge || c.parents.length > 1);
  return {
    id: `c-${c.sha}`,
    shortSha: c.shortSha || c.sha.slice(0, 7),
    sha: c.sha,
    isMerge,
    branch: c.fromBranch || c.branches?.[0] || "main",
    time: c.authoredAt,
    device: c.device || c.trailers?.["Huma-Device"] || c.authorName,
    subject: c.subject,
    turnsDelta: c.turnsDelta,
    strategy: c.strategy || (isMerge ? labels.conflictResolved : labels.snapshotBadge),
  };
}
