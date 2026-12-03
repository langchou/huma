import { randomUUID } from "node:crypto";
import { existsSync, readdirSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import {
  type HarnessType,
  type HistoricalSessionSnapshot,
  materializeHandoffBundle,
} from "@huma/core";
import {
  encodeClaudeProjectPath,
  parseClaudeSessionFile,
  writeClaudeNativeJsonl,
} from "../claude-code/adapter.ts";
import {
  type AdapterRuntimeOptions,
  createHandoffRestore,
  deriveSessionTitle,
  findBinary,
  findMacApp,
  pathsMatchProject,
  resolveAdapterEnv,
  resolveAppDataDirs,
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

export interface ClaudeFamilyAdapterConfig {
  id: HarnessType;
  displayName: string;
  findSessionFiles: () => string[];
  detect: () => Promise<HarnessDetectionResult>;
  nativeRestoreProjectsDir?: string;
  cliCommand?: string;
}

/**
 * Shared adapter factory for all agents using the Claude Code JSONL transcript schema
 * (`claude-desktop`, `qoder`, `qoder-cn`).
 */
export function createClaudeJsonlFamilyAdapter(config: ClaudeFamilyAdapterConfig): HarnessAdapter {
  const retagParsed = (filePath: string, options?: ExportSessionOptions) => {
    const parsed = parseClaudeSessionFile(filePath, options);
    const turns = parsed.turns.map((turn) => ({
      ...turn,
      sourceHarness: config.id,
    }));
    const firstUser = turns.find((t) => t.role === "user")?.content ?? null;
    const title = parsed.title.startsWith("Claude Code Session ")
      ? deriveSessionTitle([firstUser], config.displayName, parsed.sessionId)
      : parsed.title;
    return { ...parsed, turns, title };
  };

  return {
    id: config.id,
    displayName: config.displayName,

    detect: config.detect,

    async listSessions(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]> {
      const files = config.findSessionFiles();
      const byId = new Map<string, RawHarnessSessionSummary>();

      for (const filePath of files) {
        let parsed;
        try {
          parsed = retagParsed(filePath);
        } catch {
          continue;
        }
        if (parsed.isSidechainFile && !filter?.includeSubagents) {
          continue;
        }
        if (parsed.turns.length === 0) {
          continue;
        }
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
      const files = config.findSessionFiles();
      let matched: ReturnType<typeof retagParsed> | null = null;
      for (const filePath of files) {
        let parsed;
        try {
          parsed = retagParsed(filePath, options);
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
      if (
        !config.nativeRestoreProjectsDir ||
        options.mode === "handoff" ||
        options.dryRun
      ) {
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
        config.nativeRestoreProjectsDir,
        encodeClaudeProjectPath(targetCwd),
        `${sessionId}.jsonl`,
      );

      if (existsSync(targetFile) && !options.force) {
        throw new Error(
          `${config.displayName} session file already exists at "${targetFile}". Pass --force to overwrite it safely.`,
        );
      }

      writeClaudeNativeJsonl(targetFile, sessionId, targetCwd, snapshot);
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

function collectClaudeDesktopSessionFiles(appDataDirs: string[]): string[] {
  const files: string[] = [];
  for (const appDir of appDataDirs) {
    const sessionsRoot = join(appDir, "local-agent-mode-sessions");
    if (!existsSync(sessionsRoot)) continue;
    const found = walkFiles(
      sessionsRoot,
      (absPath, name) =>
        name.endsWith(".jsonl") &&
        absPath.replace(/\\/g, "/").includes("/.claude/projects/"),
      9,
    );
    files.push(...found);
  }
  return files;
}

export function createClaudeDesktopAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const appDataDirs = resolveAppDataDirs(ctx, ["Claude", "Claude-3p"]);

  // Also check Windows MSIX store package locations when LOCALAPPDATA exists
  if (ctx.platform === "win32") {
    const localAppData = ctx.env.LOCALAPPDATA?.trim() || join(ctx.homeDir, "AppData", "Local");
    const packagesDir = join(localAppData, "Packages");
    if (existsSync(packagesDir)) {
      try {
        for (const entry of readdirSync(packagesDir, { withFileTypes: true })) {
          if (entry.isDirectory() && entry.name.startsWith("Claude_")) {
            appDataDirs.push(join(packagesDir, entry.name, "LocalCache", "Roaming", "Claude"));
          }
        }
      } catch {
        // ignore
      }
    }
  }

  return createClaudeJsonlFamilyAdapter({
    id: "claude-desktop",
    displayName: "Claude Desktop",
    findSessionFiles: () => collectClaudeDesktopSessionFiles(appDataDirs),
    async detect(): Promise<HarnessDetectionResult> {
      for (const appDir of appDataDirs) {
        const localSessions = join(appDir, "local-agent-mode-sessions");
        if (existsSync(localSessions)) {
          return {
            harness: "claude-desktop",
            displayName: "Claude Desktop",
            detected: true,
            dataDir: localSessions,
          };
        }
      }
      for (const appDir of appDataDirs) {
        if (
          existsSync(join(appDir, "claude_desktop_config.json")) ||
          existsSync(join(appDir, "config.json"))
        ) {
          return {
            harness: "claude-desktop",
            displayName: "Claude Desktop",
            detected: true,
            dataDir: appDir,
          };
        }
      }
      const macApp = findMacApp(["Claude.app"], ctx);
      if (macApp) {
        return {
          harness: "claude-desktop",
          displayName: "Claude Desktop",
          detected: true,
          dataDir: appDataDirs.find((d) => existsSync(d)) ?? macApp,
        };
      }
      return {
        harness: "claude-desktop",
        displayName: "Claude Desktop",
        detected: false,
        dataDir: null,
      };
    },
  });
}

function collectProjectsJsonlFiles(projectsDir: string): string[] {
  if (!existsSync(projectsDir)) return [];
  return walkFiles(projectsDir, (_abs, name) => name.endsWith(".jsonl"), 5);
}

export function createQoderAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const rootDir = ctx.env.QODER_CONFIG_DIR?.trim()
    ? resolve(ctx.env.QODER_CONFIG_DIR.trim())
    : join(ctx.homeDir, ".qoder");
  const projectsDir = join(rootDir, "projects");

  return createClaudeJsonlFamilyAdapter({
    id: "qoder",
    displayName: "Qoder",
    nativeRestoreProjectsDir: projectsDir,
    cliCommand: "qodercli",
    findSessionFiles: () => collectProjectsJsonlFiles(projectsDir),
    async detect(): Promise<HarnessDetectionResult> {
      if (existsSync(projectsDir)) {
        return {
          harness: "qoder",
          displayName: "Qoder",
          detected: true,
          dataDir: projectsDir,
        };
      }
      const bin = findBinary("qodercli", ctx);
      if (bin) {
        return {
          harness: "qoder",
          displayName: "Qoder",
          detected: true,
          dataDir: existsSync(rootDir) ? rootDir : bin,
        };
      }
      const macApp = findMacApp(["Qoder.app"], ctx);
      if (macApp) {
        return {
          harness: "qoder",
          displayName: "Qoder",
          detected: true,
          dataDir: existsSync(rootDir) ? rootDir : macApp,
        };
      }
      return {
        harness: "qoder",
        displayName: "Qoder",
        detected: false,
        dataDir: null,
      };
    },
  });
}

export function createQoderCnAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const rootDir = ctx.env.QODERCN_CONFIG_DIR?.trim()
    ? resolve(ctx.env.QODERCN_CONFIG_DIR.trim())
    : join(ctx.homeDir, ".qoder-cn");
  const projectsDir = join(rootDir, "projects");

  return createClaudeJsonlFamilyAdapter({
    id: "qoder-cn",
    displayName: "Qoder CN",
    nativeRestoreProjectsDir: projectsDir,
    cliCommand: "qoderclicn",
    findSessionFiles: () => collectProjectsJsonlFiles(projectsDir),
    async detect(): Promise<HarnessDetectionResult> {
      if (existsSync(projectsDir)) {
        return {
          harness: "qoder-cn",
          displayName: "Qoder CN",
          detected: true,
          dataDir: projectsDir,
        };
      }
      const bin = findBinary("qoderclicn", ctx);
      if (bin) {
        return {
          harness: "qoder-cn",
          displayName: "Qoder CN",
          detected: true,
          dataDir: existsSync(rootDir) ? rootDir : bin,
        };
      }
      const macApp = findMacApp(["Qoder CN.app"], ctx);
      if (macApp) {
        return {
          harness: "qoder-cn",
          displayName: "Qoder CN",
          detected: true,
          dataDir: existsSync(rootDir) ? rootDir : macApp,
        };
      }
      return {
        harness: "qoder-cn",
        displayName: "Qoder CN",
        detected: false,
        dataDir: null,
      };
    },
  });
}
