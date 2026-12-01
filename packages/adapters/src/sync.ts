import {
  type BranchInfo,
  GLOBAL_PROJECT_FINGERPRINT,
  type HarnessType,
  type HistoricalSessionSnapshot,
  type ImportSessionResult,
  type ProjectIdentity,
  resolveProjectIdentity,
  type HumaRepository,
} from "@huma/core";
import type { AdapterRegistry } from "./registry.ts";
import type {
  RawHarnessSessionSummary,
  RestoreSessionOptions,
  RestoreSessionResult,
} from "./types.ts";

export type LiveSyncState = "untracked" | "modified" | "synced";

export interface LiveSessionStatus {
  summary: RawHarnessSessionSummary;
  projectFingerprint: string;
  projectName: string;
  syncState: LiveSyncState;
  trackedSlug: string | null;
  trackedTurnCount: number;
  trackedUpdatedAt: string | null;
}

export interface DiscoverLiveSessionsOptions {
  cwd?: string;
  projectFingerprint?: string;
  all?: boolean;
  harness?: HarnessType;
  includeSubagents?: boolean;
}

export interface IngestLiveSessionsOptions extends DiscoverLiveSessionsOptions {
  conversationId?: string;
  includeToolResults?: boolean;
  includeSystemMessages?: boolean;
}

export interface IngestLiveSessionsResult {
  imported: ImportSessionResult[];
  created: number;
  updated: number;
  unchanged: number;
  totalTurnsAdded: number;
  totalArtifactsWritten: number;
}

export async function discoverLiveSessions(
  registry: AdapterRegistry,
  repo: HumaRepository,
  options?: DiscoverLiveSessionsOptions,
): Promise<LiveSessionStatus[]> {
  const targetIdentity =
    !options?.all && !options?.projectFingerprint && options?.cwd
      ? await resolveProjectIdentity(options.cwd)
      : null;
  const filterFingerprint = options?.all
    ? null
    : (options?.projectFingerprint ?? targetIdentity?.fingerprint ?? null);

  const identityCache = new Map<string, ProjectIdentity>();
  const resolveCached = async (projectPath: string | null): Promise<ProjectIdentity> => {
    const key = projectPath ?? "__GLOBAL__";
    const cached = identityCache.get(key);
    if (cached) {
      return cached;
    }
    const id = await resolveProjectIdentity(projectPath);
    identityCache.set(key, id);
    return id;
  };

  const adapters = registry.list().filter((adapter) => {
    if (options?.harness && adapter.id !== options.harness) {
      return false;
    }
    return typeof adapter.listSessions === "function";
  });

  const results: LiveSessionStatus[] = [];

  for (const adapter of adapters) {
    const detection = await adapter.detect();
    if (!detection.detected || !adapter.listSessions) {
      continue;
    }

    const rawSessions = await adapter.listSessions({
      includeSubagents: options?.includeSubagents,
    });

    for (const summary of rawSessions) {
      const identity = await resolveCached(summary.projectPath);
      if (filterFingerprint && identity.fingerprint !== filterFingerprint) {
        continue;
      }

      const tracked = repo.isInitialized()
        ? repo.findSessionBySource(identity.fingerprint, adapter.id, summary.conversationId)
        : null;

      let syncState: LiveSyncState = "untracked";
      if (tracked) {
        const liveMs = Date.parse(summary.updatedAt);
        const trackedMs = Date.parse(tracked.meta.updatedAt);
        if (!Number.isNaN(liveMs) && !Number.isNaN(trackedMs) && liveMs > trackedMs + 1000) {
          syncState = "modified";
        } else {
          syncState = "synced";
        }
      }

      results.push({
        summary,
        projectFingerprint: identity.fingerprint,
        projectName: identity.name,
        syncState,
        trackedSlug: tracked?.meta.slug ?? null,
        trackedTurnCount: tracked?.turns.length ?? 0,
        trackedUpdatedAt: tracked?.meta.updatedAt ?? null,
      });
    }
  }

  return results.sort((a, b) => b.summary.updatedAt.localeCompare(a.summary.updatedAt));
}

export async function ingestLiveSessions(
  registry: AdapterRegistry,
  repo: HumaRepository,
  options?: IngestLiveSessionsOptions,
): Promise<IngestLiveSessionsResult> {
  repo.ensureInitialized();

  const live = await discoverLiveSessions(registry, repo, {
    cwd: options?.cwd,
    projectFingerprint: options?.projectFingerprint,
    all: options?.all || Boolean(options?.conversationId),
    harness: options?.harness,
    includeSubagents: options?.includeSubagents,
  });

  let candidates = live.filter((item) => item.summary.hasTranscript);
  if (options?.conversationId) {
    const needle = options.conversationId.trim();
    candidates = candidates.filter(
      (item) =>
        item.summary.conversationId === needle ||
        (needle.length >= 6 && item.summary.conversationId.startsWith(needle)),
    );
    if (candidates.length === 0) {
      throw new Error(`No live harness conversation matched "${options.conversationId}".`);
    }
  }

  const imported: ImportSessionResult[] = [];
  let created = 0;
  let updated = 0;
  let unchanged = 0;
  let totalTurnsAdded = 0;
  let totalArtifactsWritten = 0;

  for (const item of candidates) {
    const adapter = registry.get(item.summary.harness);
    if (!adapter?.exportSession) {
      continue;
    }

    const exported = await adapter.exportSession(item.summary.conversationId, {
      includeToolResults: options?.includeToolResults,
      includeSystemMessages: options?.includeSystemMessages,
    });

    const result = await repo.importSession({
      cwd: exported.projectPath,
      projectFingerprint: exported.projectPath ? undefined : GLOBAL_PROJECT_FINGERPRINT,
      title: exported.meta.title,
      sourceHarness: exported.meta.sourceHarness,
      sourceConversationId: exported.meta.sourceConversationId,
      tags: exported.meta.tags,
      metadata: exported.meta.metadata,
      createdAt: exported.meta.createdAt,
      updatedAt: exported.meta.updatedAt,
      turns: exported.turns,
      artifacts: exported.artifacts,
      contextMarkdown: exported.contextMarkdown,
    });

    imported.push(result);
    if (result.action === "created") created += 1;
    else if (result.action === "updated") updated += 1;
    else unchanged += 1;

    totalTurnsAdded += result.turnsAdded;
    totalArtifactsWritten += result.artifactsWritten;
  }

  return {
    imported,
    created,
    updated,
    unchanged,
    totalTurnsAdded,
    totalArtifactsWritten,
  };
}

export type CheckoutActionResult =
  | {
      kind: "branch_switched";
      branch: BranchInfo;
      sessionsOnBranch: number;
    }
  | {
      kind: "session_restored";
      snapshot: HistoricalSessionSnapshot;
      restore: RestoreSessionResult;
    };

export interface CheckoutSessionOptions {
  target: string;
  cwd?: string;
  projectFingerprint?: string;
  sessionSlug?: string;
  to?: HarnessType | "handoff";
  mode?: RestoreSessionOptions["mode"];
  model?: string;
  projectId?: string;
  outDir?: string;
  dryRun?: boolean;
  noPrompt?: boolean;
  force?: boolean;
}

function buildGenericLaunchHint(
  targetHarness: HarnessType | "handoff",
  handoffPath: string,
  targetProjectPath?: string | null,
): string {
  const quoted = JSON.stringify(handoffPath);
  const cdPrefix = targetProjectPath ? `cd ${JSON.stringify(targetProjectPath)} && ` : "";
  switch (targetHarness) {
    case "claude-code":
      return `${cdPrefix}claude "Read ${handoffPath} and continue the restored session."`;
    case "codex":
      return `${cdPrefix}codex "Read ${handoffPath} and continue the restored session."`;
    case "gemini-cli":
      return `${cdPrefix}gemini -i "Read ${handoffPath} and continue the restored session."`;
    case "pi":
      return `${cdPrefix}pi "Read ${handoffPath} and continue the restored session."`;
    case "pi-desktop":
      return `Open ${handoffPath} in Pi Desktop to continue.`;
    case "workbuddy":
      return `Open ${handoffPath} in WorkBuddy to continue.`;
    case "antigravity":
    case "agy-cli":
      return `${cdPrefix}agy -i "$(cat ${quoted})"`;
    case "kimi": {
      const workDirFlag = targetProjectPath
        ? ` --work-dir ${JSON.stringify(targetProjectPath)}`
        : "";
      return `${cdPrefix}kimi${workDirFlag} --prompt "Read ${handoffPath} and continue the restored session."`;
    }
    case "zcode":
      return `${cdPrefix}zcode -p "Read ${handoffPath} and continue the restored session."`;
    default:
      return `Open ${handoffPath} in your AI coding harness to continue.`;
  }
}

async function resolveSessionSnapshotAtRef(
  repo: HumaRepository,
  ref: string,
  slugOrId: string,
  preferredProjectFingerprint?: string,
): Promise<HistoricalSessionSnapshot> {
  const allAtRef = await repo.listSessionsAtRef(ref);
  const findIn = (list: typeof allAtRef) =>
    list.find((s) => s.meta.slug === slugOrId) ??
    list.find((s) => s.meta.sourceConversationId === slugOrId) ??
    list.find((s) => s.meta.id === slugOrId) ??
    list.find(
      (s) =>
        slugOrId.length >= 6 &&
        ((s.meta.sourceConversationId && s.meta.sourceConversationId.startsWith(slugOrId)) ||
          s.meta.id.startsWith(slugOrId)),
    );

  const preferredList = preferredProjectFingerprint
    ? allAtRef.filter((s) => s.projectFingerprint === preferredProjectFingerprint)
    : [];

  const match = findIn(preferredList) ?? findIn(allAtRef);
  if (!match) {
    throw new Error(`Session "${slugOrId}" not found at ref "${ref}".`);
  }

  const snapshot = await repo.getSessionAtRef(ref, match.projectFingerprint, match.meta.slug);
  if (!snapshot) {
    throw new Error(
      `Failed to load session "${match.meta.slug}" in project "${match.projectFingerprint}" at ref "${ref}".`,
    );
  }
  return snapshot;
}

export async function checkoutRefOrSession(
  registry: AdapterRegistry,
  repo: HumaRepository,
  options: CheckoutSessionOptions,
): Promise<CheckoutActionResult> {
  repo.ensureInitialized();

  const preferredIdentity =
    !options.projectFingerprint && options.cwd
      ? await resolveProjectIdentity(options.cwd)
      : null;
  const preferredFp = options.projectFingerprint ?? preferredIdentity?.fingerprint;

  let snapshot: HistoricalSessionSnapshot | null = null;
  const rawTarget = options.target.trim();

  // Case 1: Explicit <ref>:<sessionSlug> syntax
  const colonIdx = rawTarget.indexOf(":");
  if (colonIdx > 0 && !options.sessionSlug) {
    const refPart = rawTarget.slice(0, colonIdx);
    const slugPart = rawTarget.slice(colonIdx + 1);
    snapshot = await resolveSessionSnapshotAtRef(repo, refPart, slugPart, preferredFp);
  }
  // Case 2: Explicit --session <slug> paired with <ref>
  else if (options.sessionSlug) {
    snapshot = await resolveSessionSnapshotAtRef(repo, rawTarget, options.sessionSlug, preferredFp);
  } else {
    // Case 3: Check if target matches an existing session slug/ID at HEAD
    const directSession = repo.findSessionAcrossProjects(rawTarget, preferredFp);
    if (directSession) {
      snapshot = await repo.getSessionAtRef(
        "HEAD",
        directSession.projectFingerprint,
        directSession.meta.slug,
      );
    } else {
      // Case 4: Target is a Git ref (branch, checkpoint, or commit SHA)
      const resolvedCommit = await repo.resolveRef(rawTarget);
      const branches = await repo.listBranches();
      const isLocalBranch = branches.some((b) => b.name === rawTarget);

      // If no restore target requested and it's a local branch, switch branches directly
      if (isLocalBranch && !options.to && !options.mode && !options.outDir) {
        const branch = await repo.switchBranch(rawTarget);
        const sessionsOnBranch = repo.listSessions({
          projectFingerprint: preferredFp,
          all: !preferredFp,
        }).length;
        return {
          kind: "branch_switched",
          branch,
          sessionsOnBranch,
        };
      }

      // Otherwise restore the session at that historical ref
      const sessionsAtRef = await repo.listSessionsAtRef(resolvedCommit, preferredFp);
      const fallbackAll =
        sessionsAtRef.length > 0 ? sessionsAtRef : await repo.listSessionsAtRef(resolvedCommit);

      if (fallbackAll.length === 0) {
        throw new Error(`No sessions found at ref "${rawTarget}".`);
      }
      if (fallbackAll.length > 1) {
        const choices = fallbackAll.map((s) => `${rawTarget}:${s.meta.slug}`).join(", ");
        throw new Error(
          `Multiple sessions exist at "${rawTarget}". Specify one with --session <slug> or <ref>:<slug> (available: ${choices}).`,
        );
      }

      const only = fallbackAll[0]!;
      snapshot = await repo.getSessionAtRef(rawTarget, only.projectFingerprint, only.meta.slug);
    }
  }

  if (!snapshot) {
    throw new Error(`Could not resolve session or ref "${rawTarget}".`);
  }

  const targetHarness = options.to ?? snapshot.meta.sourceHarness;
  const targetProjectPath =
    preferredIdentity?.rootPath ??
    repo.loadDevicePaths().projects[snapshot.projectFingerprint]?.primaryPath ??
    options.cwd ??
    null;

  if (targetHarness !== "handoff") {
    const adapter = registry.get(targetHarness);
    if (adapter?.restoreSession) {
      const restore = await adapter.restoreSession(snapshot, {
        paths: repo.paths,
        targetProjectPath,
        mode: options.mode,
        model: options.model,
        projectId: options.projectId,
        outDir: options.outDir,
        dryRun: options.dryRun,
        noPrompt: options.noPrompt,
        force: options.force,
      });
      return { kind: "session_restored", snapshot, restore };
    }
  }

  // Universal cross-harness / handoff fallback
  const handoffBundle = repo.materializeHandoff(snapshot, {
    outDir: options.outDir,
    targetHarness,
  });
  const launchCommand = buildGenericLaunchHint(
    targetHarness,
    handoffBundle.handoffPath,
    targetProjectPath,
  );

  return {
    kind: "session_restored",
    snapshot,
    restore: {
      harness: targetHarness,
      mode: "handoff",
      handoffBundle,
      launchCommand,
      instructions: [
        `Materialized portable handoff bundle for "${targetHarness}" at: ${handoffBundle.handoffPath}`,
        `Continue with: ${launchCommand}`,
      ].join("\n"),
    },
  };
}
