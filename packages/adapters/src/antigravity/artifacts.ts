import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { extname, join, posix } from "node:path";
import { isJunkDirectoryName, shouldIncludeArtifact, type TriagePolicy } from "../triage.ts";
import type { ExportedArtifact } from "../types.ts";
import type { ParsedTranscriptResult } from "./transcript.ts";

const MIME_BY_EXT: Record<string, string> = {
  ".md": "text/markdown",
  ".txt": "text/plain",
  ".json": "application/json",
  ".yaml": "application/yaml",
  ".yml": "application/yaml",
  ".html": "text/html",
  ".htm": "text/html",
  ".css": "text/css",
  ".js": "application/javascript",
  ".ts": "text/typescript",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".gif": "image/gif",
  ".pdf": "application/pdf",
  ".mp4": "video/mp4",
  ".wav": "audio/wav",
};

export function inferMimeType(filename: string): string | undefined {
  return MIME_BY_EXT[extname(filename).toLowerCase()];
}

function isExcludedEntry(name: string, isDirectory: boolean): boolean {
  if (name.startsWith(".")) {
    return true;
  }
  if (name.endsWith(".metadata.json")) {
    return true;
  }
  if (isDirectory && isJunkDirectoryName(name)) {
    return true;
  }
  return false;
}

function readMetadataSummary(fileAbsPath: string): string | undefined {
  const sidecarPath = `${fileAbsPath}.metadata.json`;
  if (!existsSync(sidecarPath)) {
    return undefined;
  }
  try {
    const parsed = JSON.parse(readFileSync(sidecarPath, "utf-8")) as { summary?: unknown };
    return typeof parsed.summary === "string" && parsed.summary.trim().length > 0
      ? parsed.summary.trim()
      : undefined;
  } catch {
    return undefined;
  }
}

export function collectAntigravityArtifacts(
  brainConvDir: string,
  triagePolicy?: TriagePolicy,
): ExportedArtifact[] {
  if (!existsSync(brainConvDir)) {
    return [];
  }

  const artifacts: ExportedArtifact[] = [];

  const walk = (currentDir: string, relPrefix: string): void => {
    for (const entry of readdirSync(currentDir, { withFileTypes: true })) {
      const isDir = entry.isDirectory();
      if (isExcludedEntry(entry.name, isDir)) {
        continue;
      }
      const absPath = join(currentDir, entry.name);
      const relPath = relPrefix ? posix.join(relPrefix, entry.name) : entry.name;

      if (isDir) {
        walk(absPath, relPath);
      } else if (entry.isFile()) {
        // Check triage rules using file metadata BEFORE reading potentially huge media/archives into RAM
        let sizeBytes: number;
        try {
          sizeBytes = statSync(absPath).size;
        } catch {
          continue;
        }
        if (!shouldIncludeArtifact(relPath, sizeBytes, triagePolicy)) {
          continue;
        }
        const content = new Uint8Array(readFileSync(absPath));
        artifacts.push({
          relativeName: relPath,
          content,
          mimeType: inferMimeType(entry.name),
          summary: readMetadataSummary(absPath),
        });
      }
    }
  };

  walk(brainConvDir, "");
  return artifacts.sort((a, b) => a.relativeName.localeCompare(b.relativeName));
}

export function synthesizeAntigravityContext(input: {
  title: string;
  conversationId: string;
  projectPath: string | null;
  transcript: ParsedTranscriptResult;
  artifacts: ExportedArtifact[];
}): string {
  const lines: string[] = [];
  lines.push(`# ${input.title}`);
  lines.push("");
  lines.push(`- **Source Harness**: \`antigravity\``);
  lines.push(`- **Conversation ID**: \`${input.conversationId}\``);
  if (input.projectPath) {
    lines.push(`- **Workspace**: \`${input.projectPath}\``);
  }
  if (input.transcript.modelsUsed.length > 0) {
    lines.push(`- **Models**: ${input.transcript.modelsUsed.map((m) => `\`${m}\``).join(", ")}`);
  }
  lines.push(`- **Captured Turns**: ${input.transcript.turns.length}`);
  if (input.transcript.totalInputTokens > 0 || input.transcript.totalOutputTokens > 0) {
    lines.push(
      `- **Token Usage**: input=${input.transcript.totalInputTokens}, output=${input.transcript.totalOutputTokens}, cache_read=${input.transcript.totalCacheReadTokens}`,
    );
  }

  // Latest compaction checkpoint if any
  const checkpoints = input.transcript.turns.filter(
    (t) => t.type === "checkpoint" && t.content.trim().length > 0,
  );
  const latestCheckpoint = checkpoints[checkpoints.length - 1];
  if (latestCheckpoint) {
    lines.push("");
    lines.push("## Latest Compaction Summary");
    lines.push("");
    const preview =
      latestCheckpoint.content.length > 2400
        ? `${latestCheckpoint.content.slice(0, 2400)}\n\n…[truncated]`
        : latestCheckpoint.content;
    lines.push(preview);
  }

  // User prompts timeline
  const userTurns = input.transcript.turns.filter(
    (t) => t.role === "user" && t.content.trim().length > 0,
  );
  if (userTurns.length > 0) {
    lines.push("");
    lines.push("## User Requests");
    for (const u of userTurns.slice(-10)) {
      const compact = u.content.replace(/\s+/g, " ").trim();
      const short = compact.length > 240 ? `${compact.slice(0, 239)}…` : compact;
      lines.push(`- [#${String(u.sequence ?? 0).padStart(4, "0")}] ${short}`);
    }
  }

  // Assistant text replies (latest highlights)
  const assistantReplies = input.transcript.turns.filter(
    (t) => t.role === "assistant" && t.type === "message" && t.content.trim().length > 0,
  );
  const lastReply = assistantReplies[assistantReplies.length - 1];
  if (lastReply) {
    lines.push("");
    lines.push("## Latest Assistant Response");
    lines.push("");
    const preview =
      lastReply.content.length > 1600
        ? `${lastReply.content.slice(0, 1600)}\n\n…[truncated]`
        : lastReply.content;
    lines.push(preview);
  }

  // Artifacts index
  if (input.artifacts.length > 0) {
    lines.push("");
    lines.push("## Artifacts");
    for (const art of input.artifacts) {
      if (art.summary) {
        lines.push(`- \`${art.relativeName}\` — ${art.summary}`);
      } else {
        lines.push(`- \`${art.relativeName}\` (${art.content.byteLength} B)`);
      }
    }
  }

  lines.push("");
  return lines.join("\n");
}
