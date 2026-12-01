import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join, posix } from "node:path";
import type {
  BlobPointer,
  HarnessType,
  MergeRecord,
  ProjectMeta,
  SessionMeta,
  Turn,
} from "../schema/index.ts";
import type { HumaPaths } from "../utils/paths.ts";

export interface HistoricalArtifact {
  relativeName: string;
  content: Uint8Array | null;
  isBlobPointer: boolean;
  pointer?: BlobPointer;
  missingBlob?: boolean;
}

export interface HistoricalSessionSnapshot {
  ref: string;
  commitSha: string;
  projectFingerprint: string;
  projectMeta: ProjectMeta | null;
  meta: SessionMeta;
  turns: Turn[];
  artifacts: HistoricalArtifact[];
  context: string;
  merges: MergeRecord[];
}

export interface HandoffBundleOptions {
  outDir?: string;
  targetHarness?: HarnessType | "handoff";
  maxRecentTurns?: number;
  maxTurnChars?: number;
}

export interface MaterializedArtifactInfo {
  relativeName: string;
  localPath: string | null;
  sizeBytes: number;
  missingBlob: boolean;
}

export interface HandoffBundleResult {
  bundleDir: string;
  handoffPath: string;
  artifactsDir: string;
  promptText: string;
  artifacts: MaterializedArtifactInfo[];
  missingBlobs: string[];
}

export function buildHandoffPrompt(
  snapshot: HistoricalSessionSnapshot,
  artifacts: MaterializedArtifactInfo[],
  options?: { maxRecentTurns?: number; maxTurnChars?: number },
): string {
  const maxRecentTurns = options?.maxRecentTurns ?? 16;
  const maxTurnChars = options?.maxTurnChars ?? 1800;

  const lines: string[] = [];
  lines.push(`# Session Handoff: ${snapshot.meta.title}`);
  lines.push("");
  lines.push(
    "You are continuing an AI coding session restored via `huma`. Review the context, recent turns, and materialized artifacts below before continuing the user's work.",
  );
  lines.push("");
  lines.push("## Session Metadata");
  lines.push(`- **Session**: \`${snapshot.meta.slug}\` (ID: \`${snapshot.meta.id}\`)`);
  lines.push(
    `- **Project**: ${snapshot.projectMeta?.name ?? snapshot.projectFingerprint} (\`${snapshot.projectFingerprint}\`)`,
  );
  if (snapshot.projectMeta?.gitRemoteUrl) {
    lines.push(`- **Git Remote**: \`${snapshot.projectMeta.gitRemoteUrl}\``);
  }
  lines.push(`- **Restored From Ref**: \`${snapshot.ref}\` (\`${snapshot.commitSha.slice(0, 7)}\`)`);
  lines.push(
    `- **Origin**: harness=\`${snapshot.meta.sourceHarness}\`, device=\`${snapshot.meta.sourceDevice}\``,
  );
  if (snapshot.meta.codeBranch || snapshot.meta.codeCommitSha) {
    const codeRef = [snapshot.meta.codeBranch, snapshot.meta.codeCommitSha?.slice(0, 7)]
      .filter(Boolean)
      .join(" @ ");
    lines.push(`- **Code Revision At Snapshot**: \`${codeRef}\``);
  }
  if (snapshot.meta.tags.length > 0) {
    lines.push(`- **Tags**: ${snapshot.meta.tags.map((t) => `\`${t}\``).join(", ")}`);
  }

  // Rolling context summary
  if (snapshot.context.trim().length > 0) {
    lines.push("");
    lines.push("## Context Summary (`context.md`)");
    lines.push("");
    lines.push(snapshot.context.trim());
  }

  // Latest compaction checkpoint if present
  const checkpoints = snapshot.turns.filter((t) => t.type === "checkpoint" && t.content.trim());
  const latestCheckpoint = checkpoints[checkpoints.length - 1];
  if (latestCheckpoint) {
    lines.push("");
    lines.push(`## Latest Checkpoint (Turn #${latestCheckpoint.sequence})`);
    lines.push("");
    lines.push(truncateBlock(latestCheckpoint.content.trim(), 3200));
  }

  // Curated recent user/assistant turns
  const meaningfulTurns = snapshot.turns.filter(
    (t) =>
      (t.role === "user" || t.role === "assistant") &&
      (t.content.trim().length > 0 || (t.toolCalls && t.toolCalls.length > 0)),
  );
  const recent = meaningfulTurns.slice(-maxRecentTurns);

  if (recent.length > 0) {
    lines.push("");
    lines.push(
      `## Recent Conversation Turns (showing ${recent.length} of ${meaningfulTurns.length})`,
    );
    for (const turn of recent) {
      const header = `### #${String(turn.sequence).padStart(4, "0")} ${turn.role.toUpperCase()}${turn.model ? ` (${turn.model})` : ""} · ${turn.createdAt}`;
      lines.push("");
      lines.push(header);
      if (turn.content.trim().length > 0) {
        lines.push(truncateBlock(turn.content.trim(), maxTurnChars));
      } else if (turn.toolCalls && turn.toolCalls.length > 0) {
        const names = turn.toolCalls.map((tc) => `\`${tc.name}\``).join(", ");
        lines.push(`_Tool calls_: ${names}`);
      }
    }
  }

  // Materialized artifacts
  if (artifacts.length > 0) {
    lines.push("");
    lines.push("## Restored Artifacts");
    for (const art of artifacts) {
      if (art.missingBlob || !art.localPath) {
        lines.push(`- \`${art.relativeName}\` (${art.sizeBytes} B) — _blob not fetched locally_`);
      } else {
        lines.push(`- \`${art.relativeName}\` (${art.sizeBytes} B) → \`${art.localPath}\``);
      }
    }
  }

  // Merge history if any
  if (snapshot.merges.length > 0) {
    lines.push("");
    lines.push("## Prior Merge Decisions");
    for (const merge of snapshot.merges.slice(-3)) {
      lines.push(`- **${merge.id}** (${merge.strategy}, ${merge.mergedAt}): ${merge.summary}`);
    }
  }

  lines.push("");
  return lines.join("\n");
}

export function materializeHandoffBundle(
  paths: HumaPaths,
  snapshot: HistoricalSessionSnapshot,
  options?: HandoffBundleOptions,
): HandoffBundleResult {
  const shortSha = snapshot.commitSha.slice(0, 7);
  const bundleDir =
    options?.outDir ??
    join(
      paths.cacheDir,
      "checkouts",
      snapshot.projectFingerprint,
      `${snapshot.meta.slug}-${shortSha}`,
    );
  const artifactsDir = join(bundleDir, "artifacts");

  mkdirSync(bundleDir, { recursive: true });
  mkdirSync(artifactsDir, { recursive: true });

  const materialized: MaterializedArtifactInfo[] = [];
  const missingBlobs: string[] = [];

  for (const art of snapshot.artifacts) {
    const safeRel = posix.normalize(art.relativeName.replace(/\\/g, "/")).replace(/^\/+/, "");
    if (!safeRel || safeRel === ".." || safeRel.startsWith("../")) {
      continue;
    }
    // Skip internal native-mirror artifacts when materializing human-facing HANDOFF.md bundles
    if (safeRel === ".huma-native" || safeRel.startsWith(".huma-native/")) {
      continue;
    }

    if (art.content === null || art.missingBlob) {
      missingBlobs.push(safeRel);
      materialized.push({
        relativeName: safeRel,
        localPath: null,
        sizeBytes: art.pointer?.sizeBytes ?? 0,
        missingBlob: true,
      });
      continue;
    }

    const outPath = join(artifactsDir, ...safeRel.split("/"));
    mkdirSync(dirname(outPath), { recursive: true });
    writeFileSync(outPath, art.content);
    materialized.push({
      relativeName: safeRel,
      localPath: outPath,
      sizeBytes: art.content.byteLength,
      missingBlob: false,
    });
  }

  const promptText = buildHandoffPrompt(snapshot, materialized, {
    maxRecentTurns: options?.maxRecentTurns,
    maxTurnChars: options?.maxTurnChars,
  });

  const handoffPath = join(bundleDir, "HANDOFF.md");
  writeFileSync(handoffPath, promptText, "utf-8");

  return {
    bundleDir,
    handoffPath,
    artifactsDir,
    promptText,
    artifacts: materialized,
    missingBlobs,
  };
}

function truncateBlock(text: string, maxChars: number): string {
  if (text.length <= maxChars) {
    return text;
  }
  return `${text.slice(0, maxChars - 16)}\n\n…[truncated]`;
}
