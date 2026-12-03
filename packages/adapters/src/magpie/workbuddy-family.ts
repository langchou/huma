import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import {
  type HarnessType,
  type HistoricalSessionSnapshot,
  materializeHandoffBundle,
} from "@huma/core";
import {
  encodeWorkBuddyProjectPath,
  parseWorkBuddySessionFile,
} from "../workbuddy/adapter.ts";
import {
  type AdapterRuntimeOptions,
  createHandoffRestore,
  deriveSessionTitle,
  findBinary,
  findMacApp,
  pathsMatchProject,
  resolveAdapterEnv,
  safeStatMtimeIso,
  synthesizeMarkdownContext,
  walkFiles,
} from "../shared/utils.ts";
import type {
  ExportedHarnessSession,
  ExportSessionOptions,
  HarnessAdapter,
  HarnessDetectionResult,
  ListSessionsFilter,
  RawHarnessSessionSummary,
  RestoreSessionOptions,
  RestoreSessionResult,
} from "../types.ts";

const UUID_REGEX = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

export interface WorkBuddyFamilyAdapterConfig {
  id: HarnessType;
  displayName: string;
  projectsDir: string;
  hostKind: string;
  detect: () => Promise<HarnessDetectionResult>;
  cliCommand?: string;
}

function readSiblingMeta(filePath: string): { title?: string; cwd?: string } {
  const metaPath = filePath.replace(/\.jsonl$/, ".meta.json");
  if (!existsSync(metaPath)) return {};
  try {
    const parsed = JSON.parse(readFileSync(metaPath, "utf-8")) as Record<string, unknown>;
    return {
      title:
        typeof parsed.customTitle === "string" && parsed.customTitle.trim()
          ? parsed.customTitle.trim()
          : typeof parsed.title === "string" && parsed.title.trim()
            ? parsed.title.trim()
            : undefined,
      cwd:
        typeof parsed.cwd === "string" && parsed.cwd.trim()
          ? parsed.cwd.trim()
          : typeof parsed.workspacePath === "string" && parsed.workspacePath.trim()
            ? parsed.workspacePath.trim()
            : undefined,
    };
  } catch {
    return {};
  }
}

function writeWorkBuddyFamilyJsonl(params: {
  targetFile: string;
  sessionId: string;
  targetCwd: string;
  hostKind: string;
  snapshot: HistoricalSessionSnapshot;
}): void {
  const { targetFile, sessionId, targetCwd, hostKind, snapshot } = params;
  const createdAtMs = Date.parse(snapshot.meta.createdAt) || Date.now();
  const lines: string[] = [];

  lines.push(
    JSON.stringify({
      type: "session-meta",
      id: randomUUID(),
      sessionId,
      timestamp: createdAtMs,
      meta: { "codebuddy.ai/hostKind": hostKind },
    }),
  );

  if (snapshot.meta.title?.trim()) {
    lines.push(
      JSON.stringify({
        timestamp: createdAtMs,
        type: "ai-title",
        aiTitle: snapshot.meta.title.trim(),
        sessionId,
        cwd: targetCwd,
      }),
    );
  }

  let prevId: string | null = null;
  for (const turn of snapshot.turns) {
    if (turn.role !== "user" && turn.role !== "assistant") continue;
    const tsMs = Date.parse(turn.createdAt) || Date.now();
    const id = randomUUID();
    if (turn.role === "user") {
      lines.push(
        JSON.stringify({
          id,
          ...(prevId ? { parentId: prevId } : {}),
          timestamp: tsMs,
          type: "message",
          role: "user",
          content: [{ type: "input_text", text: turn.content }],
          sessionId,
          cwd: targetCwd,
        }),
      );
      prevId = id;
      continue;
    }

    if (turn.thinking?.trim()) {
      const rId = randomUUID();
      lines.push(
        JSON.stringify({
          id: rId,
          ...(prevId ? { parentId: prevId } : {}),
          timestamp: tsMs,
          type: "reasoning",
          content: [],
          rawContent: [{ type: "reasoning_text", text: turn.thinking }],
          providerData: turn.model ? { model: turn.model } : undefined,
          sessionId,
          cwd: targetCwd,
        }),
      );
      prevId = rId;
    }

    lines.push(
      JSON.stringify({
        id,
        ...(prevId ? { parentId: prevId } : {}),
        timestamp: tsMs,
        type: "message",
        role: "assistant",
        content: [{ type: "output_text", text: turn.content }],
        providerData: turn.model ? { model: turn.model } : undefined,
        sessionId,
        cwd: targetCwd,
      }),
    );
    prevId = id;
  }

  mkdirSync(dirname(targetFile), { recursive: true });
  const tmpPath = `${targetFile}.huma-tmp-${process.pid}-${Date.now()}`;
  writeFileSync(tmpPath, `${lines.join("\n")}\n`, "utf-8");
  renameSync(tmpPath, targetFile);
}

/**
 * Shared adapter factory for all agents using WorkBuddy / OpenAI Agents SDK JSONL
 * (`codebuddy`, `workbuddy-ai`).
 */
export function createWorkBuddyJsonlFamilyAdapter(
  config: WorkBuddyFamilyAdapterConfig,
): HarnessAdapter {
  const findSessionFiles = (): string[] =>
    walkFiles(config.projectsDir, (_abs, name) => name.endsWith(".jsonl"), 8);

  const parseRetagged = (filePath: string, options?: ExportSessionOptions) => {
    const parsed = parseWorkBuddySessionFile(filePath, options);
    const meta = readSiblingMeta(filePath);
    const turns = parsed.turns.map((t) => ({ ...t, sourceHarness: config.id }));
    const firstUser = turns.find((t) => t.role === "user")?.content ?? null;
    const title = deriveSessionTitle(
      [meta.title, parsed.aiTitle, firstUser],
      config.displayName,
      parsed.sessionId,
    );
    return {
      ...parsed,
      cwd: parsed.cwd ?? meta.cwd ?? null,
      turns,
      title,
    };
  };

  return {
    id: config.id,
    displayName: config.displayName,

    detect: config.detect,

    async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
      const files = findSessionFiles();
      const byId = new Map<string, RawHarnessSessionSummary>();

      for (const filePath of files) {
        let parsed;
        try {
          parsed = parseRetagged(filePath);
        } catch {
          continue;
        }
        if (parsed.turns.length === 0) continue;
        if (filter?.projectPath && !pathsMatchProject(parsed.cwd, filter.projectPath)) {
          continue;
        }

        const updatedAt = parsed.lastTimestamp ?? safeStatMtimeIso(filePath);
        const summary: RawHarnessSessionSummary = {
          harness: config.id,
          conversationId: parsed.sessionId,
          title: parsed.title,
          projectPath: parsed.cwd,
          workspacePaths: parsed.cwd ? [parsed.cwd] : [],
          updatedAt,
          stepCount: parsed.turns.length,
          hasTranscript: true,
        };
        const prev = byId.get(summary.conversationId);
        if (!prev || summary.updatedAt.localeCompare(prev.updatedAt) > 0) {
          byId.set(summary.conversationId, summary);
        }
      }

      const summaries = Array.from(byId.values());
      summaries.sort((a, b) => b.updatedAt.localeCompare(a.updatedAt));
      if (filter?.limit && filter.limit > 0) {
        return summaries.slice(0, filter.limit);
      }
      return summaries;
    },

    async exportSession(
      conversationId: string,
      options?: ExportSessionOptions,
    ): Promise<ExportedHarnessSession> {
      const files = findSessionFiles();
      let matched: ReturnType<typeof parseRetagged> | null = null;
      for (const filePath of files) {
        let parsed;
        try {
          parsed = parseRetagged(filePath, options);
        } catch {
          continue;
        }
        if (parsed.sessionId === conversationId || basename(filePath, ".jsonl") === conversationId) {
          matched = parsed;
          break;
        }
      }

      if (!matched) {
        throw new Error(`${config.displayName} session "${conversationId}" not found.`);
      }

      const now = new Date().toISOString();
      return {
        meta: {
          title: matched.title,
          sourceHarness: config.id,
          sourceConversationId: matched.sessionId,
          codeCommitSha: null,
          codeBranch: null,
          tags: [config.id],
          metadata: matched.modelsUsed.length > 0 ? { modelsUsed: matched.modelsUsed } : undefined,
          createdAt: matched.firstTimestamp ?? now,
          updatedAt: matched.lastTimestamp ?? safeStatMtimeIso(matched.filePath),
        },
        projectPath: matched.cwd,
        turns: matched.turns,
        artifacts: [],
        contextMarkdown: synthesizeMarkdownContext({
          harness: config.id,
          title: matched.title,
          sessionId: matched.sessionId,
          projectPath: matched.cwd,
          modelsUsed: matched.modelsUsed,
          turns: matched.turns,
        }),
      };
    },

    async restoreSession(
      snapshot: HistoricalSessionSnapshot,
      options: RestoreSessionOptions,
    ): Promise<RestoreSessionResult> {
      if (options.mode === "handoff" || options.dryRun) {
        return createHandoffRestore({
          harness: config.id,
          displayName: config.displayName,
          snapshot,
          options,
          cliCommand: config.cliCommand,
        });
      }

      const handoffBundle = materializeHandoffBundle(options.paths, snapshot, {
        outDir: options.outDir,
        targetHarness: config.id,
      });
      const targetCwd = resolve(options.targetProjectPath ?? process.cwd());
      const reuseId =
        snapshot.meta.sourceHarness === config.id &&
        snapshot.meta.sourceConversationId &&
        UUID_REGEX.test(snapshot.meta.sourceConversationId);
      const sessionId = reuseId ? snapshot.meta.sourceConversationId! : randomUUID();
      const targetFile = join(
        config.projectsDir,
        encodeWorkBuddyProjectPath(targetCwd),
        `${sessionId}.jsonl`,
      );

      if (existsSync(targetFile) && !options.force) {
        throw new Error(
          `${config.displayName} session file already exists at "${targetFile}". Pass --force to overwrite it safely.`,
        );
      }

      writeWorkBuddyFamilyJsonl({
        targetFile,
        sessionId,
        targetCwd,
        hostKind: config.hostKind,
        snapshot,
      });
      const launchCommand = config.cliCommand
        ? `cd ${JSON.stringify(targetCwd)} && ${config.cliCommand} --resume ${sessionId}`
        : `Open ${config.displayName} in ${targetCwd} to continue session ${sessionId}.`;

      return {
        harness: config.id,
        mode: "native",
        conversationId: sessionId,
        nativePath: targetFile,
        handoffBundle,
        launchCommand,
        instructions: [
          `Wrote native ${config.displayName} transcript (${snapshot.turns.length} turn(s)) to: ${targetFile}`,
          `Continue with: ${launchCommand}`,
        ].join("\n"),
      };
    },
  };
}

export function createCodeBuddyAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const rootDir = ctx.env.CODEBUDDY_CONFIG_DIR?.trim()
    ? resolve(ctx.env.CODEBUDDY_CONFIG_DIR.trim())
    : join(ctx.homeDir, ".codebuddy");
  const projectsDir = join(rootDir, "projects");

  return createWorkBuddyJsonlFamilyAdapter({
    id: "codebuddy",
    displayName: "CodeBuddy",
    projectsDir,
    hostKind: "codebuddy",
    cliCommand: "codebuddy",
    async detect(): Promise<HarnessDetectionResult> {
      if (existsSync(projectsDir)) {
        return {
          harness: "codebuddy",
          displayName: "CodeBuddy",
          detected: true,
          dataDir: projectsDir,
        };
      }
      if (existsSync(rootDir)) {
        return {
          harness: "codebuddy",
          displayName: "CodeBuddy",
          detected: true,
          dataDir: rootDir,
        };
      }
      const bin = findBinary("codebuddy", ctx);
      if (bin) {
        return {
          harness: "codebuddy",
          displayName: "CodeBuddy",
          detected: true,
          dataDir: bin,
        };
      }
      const macApp = findMacApp(["CodeBuddy.app"], ctx);
      if (macApp) {
        return {
          harness: "codebuddy",
          displayName: "CodeBuddy",
          detected: true,
          dataDir: macApp,
        };
      }
      return {
        harness: "codebuddy",
        displayName: "CodeBuddy",
        detected: false,
        dataDir: null,
      };
    },
  });
}

export function createWorkBuddyAiAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const rootDir = join(ctx.homeDir, ".workbuddy-ai");
  const projectsDir = join(rootDir, "projects");

  return createWorkBuddyJsonlFamilyAdapter({
    id: "workbuddy-ai",
    displayName: "WorkBuddy AI",
    projectsDir,
    hostKind: "workbuddy-ai",
    async detect(): Promise<HarnessDetectionResult> {
      if (existsSync(projectsDir)) {
        return {
          harness: "workbuddy-ai",
          displayName: "WorkBuddy AI",
          detected: true,
          dataDir: projectsDir,
        };
      }
      if (existsSync(rootDir)) {
        return {
          harness: "workbuddy-ai",
          displayName: "WorkBuddy AI",
          detected: true,
          dataDir: rootDir,
        };
      }
      const macApp = findMacApp(["WorkBuddy AI.app"], ctx);
      if (macApp) {
        return {
          harness: "workbuddy-ai",
          displayName: "WorkBuddy AI",
          detected: true,
          dataDir: macApp,
        };
      }
      return {
        harness: "workbuddy-ai",
        displayName: "WorkBuddy AI",
        detected: false,
        dataDir: null,
      };
    },
  });
}
