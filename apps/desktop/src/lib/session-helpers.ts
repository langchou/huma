import type {
  SessionCommitEntry,
  SessionDetail,
  SessionHeadSummary,
  SessionSummary,
} from "./types.ts";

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

// =============================================================================
// Huma v2 Multi-Head Fork Tree, Lazy Hydration & DLP Helpers
// =============================================================================

export interface SessionHeadTreeNode {
  head: SessionHeadSummary;
  depth: number;
  parentHeadId: string | null;
  children: SessionHeadTreeNode[];
  isRoot: boolean;
  isCrossHarnessFork: boolean;
  isCrossDeviceFork: boolean;
}

function headStatusRank(status: SessionHeadSummary["status"]): number {
  if (status === "active") return 0;
  if (status === "synthesized") return 1;
  return 2;
}

function compareHeads(a: SessionHeadSummary, b: SessionHeadSummary): number {
  const rankDiff = headStatusRank(a.status) - headStatusRank(b.status);
  if (rankDiff !== 0) return rankDiff;
  const tsA = Date.parse(a.lastTurnAt || a.updatedAt || "0") || 0;
  const tsB = Date.parse(b.lastTurnAt || b.updatedAt || "0") || 0;
  if (tsB !== tsA) return tsB - tsA;
  return a.headId.localeCompare(b.headId);
}

/**
 * Builds a deterministic forest of `SessionHeadTreeNode`s representing cross-device
 * forks and cross-agent handoffs under one unified `sessionId`.
 * Safely handles empty/legacy inputs, dangling `forkedFromHeadId` references, and cycles.
 */
export function buildSessionHeadTree(
  heads?: ReadonlyArray<SessionHeadSummary> | null,
): SessionHeadTreeNode[] {
  if (!heads || heads.length === 0) return [];

  const byId = new Map<string, SessionHeadSummary>();
  for (const head of heads) {
    if (head && head.headId && !byId.has(head.headId)) {
      byId.set(head.headId, head);
    }
  }
  if (byId.size === 0) return [];

  const childIdsByParent = new Map<string, string[]>();
  const rootIds: string[] = [];

  for (const head of byId.values()) {
    const parentId =
      head.forkedFromHeadId &&
      head.forkedFromHeadId !== head.headId &&
      byId.has(head.forkedFromHeadId)
        ? head.forkedFromHeadId
        : null;

    if (parentId) {
      const list = childIdsByParent.get(parentId) ?? [];
      list.push(head.headId);
      childIdsByParent.set(parentId, list);
    } else {
      rootIds.push(head.headId);
    }
  }

  // Break any cycle by promoting remaining unvisited nodes to roots
  const visited = new Set<string>();
  const buildNode = (
    headId: string,
    depth: number,
    parent: SessionHeadSummary | null,
  ): SessionHeadTreeNode | null => {
    if (visited.has(headId)) return null;
    const head = byId.get(headId);
    if (!head) return null;
    visited.add(headId);

    const rawChildIds = childIdsByParent.get(headId) ?? [];
    const sortedChildIds = [...rawChildIds].sort((idA, idB) =>
      compareHeads(byId.get(idA)!, byId.get(idB)!),
    );
    const children: SessionHeadTreeNode[] = [];
    for (const cid of sortedChildIds) {
      const childNode = buildNode(cid, depth + 1, head);
      if (childNode) children.push(childNode);
    }

    return {
      head,
      depth,
      parentHeadId: parent ? parent.headId : null,
      children,
      isRoot: parent === null,
      isCrossHarnessFork: Boolean(parent && parent.harness !== head.harness),
      isCrossDeviceFork: Boolean(
        parent &&
          parent.ownerDeviceId &&
          head.ownerDeviceId &&
          parent.ownerDeviceId !== head.ownerDeviceId,
      ),
    };
  };

  const sortedRootIds = [...rootIds].sort((idA, idB) =>
    compareHeads(byId.get(idA)!, byId.get(idB)!),
  );
  const roots: SessionHeadTreeNode[] = [];
  for (const rid of sortedRootIds) {
    const node = buildNode(rid, 0, null);
    if (node) roots.push(node);
  }

  // Catch any cycle components that had no natural root
  if (visited.size < byId.size) {
    const remaining = [...byId.values()]
      .filter((h) => !visited.has(h.headId))
      .sort(compareHeads);
    for (const h of remaining) {
      const node = buildNode(h.headId, 0, null);
      if (node) roots.push(node);
    }
  }

  return roots;
}

/**
 * Flattens a `SessionHeadTreeNode` forest in pre-order DFS for crisp list/pill rendering.
 */
export function flattenSessionHeadTree(
  roots: ReadonlyArray<SessionHeadTreeNode>,
): SessionHeadTreeNode[] {
  const out: SessionHeadTreeNode[] = [];
  const walk = (nodes: ReadonlyArray<SessionHeadTreeNode>) => {
    for (const node of nodes) {
      out.push(node);
      if (node.children.length > 0) {
        walk(node.children);
      }
    }
  };
  walk(roots);
  return out;
}

/**
 * Counts how many heads belong to a session, defaulting gracefully to 1 for single-head legacy rows.
 */
export function countSessionHeads(
  session: Pick<SessionSummary, "headCount" | "heads"> | null | undefined,
): number {
  if (!session) return 1;
  if (typeof session.headCount === "number" && Number.isFinite(session.headCount)) {
    return Math.max(1, Math.floor(session.headCount));
  }
  if (Array.isArray(session.heads) && session.heads.length > 0) {
    return session.heads.length;
  }
  return 1;
}

function isHeadSummaryArray(
  val:
    | Pick<SessionSummary, "hasUnhydratedMirror" | "heads">
    | ReadonlyArray<SessionHeadSummary>,
): val is ReadonlyArray<SessionHeadSummary> {
  return Array.isArray(val);
}

/**
 * Returns true if any head has a remote native binary mirror that is not yet hydrated locally
 * (and was not stripped by DLP).
 */
export function hasUnhydratedHeads(
  source:
    | Pick<SessionSummary, "hasUnhydratedMirror" | "heads">
    | ReadonlyArray<SessionHeadSummary>
    | null
    | undefined,
): boolean {
  if (!source) return false;
  if (isHeadSummaryArray(source)) {
    return source.some(
      (h) => h.hasNativeMirror && !h.nativeMirrorHydrated && !h.nativeMirrorRedacted,
    );
  }
  if (Array.isArray(source.heads) && source.heads.length > 0) {
    return source.heads.some(
      (h) => h.hasNativeMirror && !h.nativeMirrorHydrated && !h.nativeMirrorRedacted,
    );
  }
  return Boolean(source.hasUnhydratedMirror);
}

/**
 * Counts heads whose native binary mirror was stripped/redacted by DLP.
 */
export function countRedactedMirrors(
  heads?: ReadonlyArray<SessionHeadSummary> | null,
): number {
  if (!heads || heads.length === 0) return 0;
  return heads.filter((h) => h.nativeMirrorRedacted).length;
}

/**
 * Produces a concise human-readable label for a session head, combining harness display name
 * and owner device ID (e.g. "Claude Code · Mac-Studio").
 */
export function formatHeadLabel(
  head: Pick<SessionHeadSummary, "harness" | "ownerDeviceId" | "headId">,
  harnessDisplayName?: string,
): string {
  const agent = (harnessDisplayName || head.harness || "").trim();
  const device = (head.ownerDeviceId || "").trim();
  if (agent && device) {
    return `${agent} · ${device}`;
  }
  if (agent) return agent;
  if (device) return device;
  return head.headId.slice(0, 12);
}

/**
 * Resolves the active head summary from a `SessionDetail`, falling back cleanly to the first head.
 */
export function resolveActiveHead(
  detail: Pick<SessionDetail, "activeHeadId" | "heads"> | null | undefined,
  requestedHeadId?: string | null,
): SessionHeadSummary | null {
  if (!detail?.heads || detail.heads.length === 0) return null;
  const preferredId = requestedHeadId || detail.activeHeadId;
  if (preferredId) {
    const found = detail.heads.find((h) => h.headId === preferredId);
    if (found) return found;
  }
  return detail.heads[0] ?? null;
}
