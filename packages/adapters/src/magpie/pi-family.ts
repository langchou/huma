import { randomUUID } from "node:crypto";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import {
  type HarnessType,
  type HistoricalSessionSnapshot,
  materializeHandoffBundle,
} from "@huma/core";
import {
  encodePiProjectPath,
  formatPiTimestampForFilename,
  parsePiSessionFile,
  writePiNativeJsonl,
} from "../pi/adapter.ts";
import {
  type AdapterRuntimeOptions,
  createHandoffRestore,
  deriveSessionTitle,
  findBinary,
  findMacApp,
  pathsMatchProject,
  resolveAdapterEnv,
  resolveAppDataDirs,
  resolveXdgDataHome,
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

export interface PiFamilyAdapterConfig {
  id: HarnessType;
  displayName: string;
  findSessionFiles: () => string[];
  detect: () => Promise<HarnessDetectionResult>;
  nativeRestoreSessionsDir?: string;
  cliCommand?: string;
}

function extractExtraPiTitle(filePath: string): string | null {
  try {
    const raw = readFileSync(filePath, "utf-8");
    const lines = raw.split(/\r?\n/).slice(0, 20);
    for (const line of lines) {
      const trimmed = line.trim();
      if (!trimmed) continue;
      try {
        const obj = JSON.parse(trimmed) as Record<string, unknown>;
        if (
          (obj.type === "title" || obj.type === "session_info" || obj.type === "session") &&
          typeof obj.title === "string" &&
          obj.title.trim()
        ) {
          return obj.title.trim();
        }
      } catch {
        // ignore malformed line
      }
    }
  } catch {
    // ignore read error
  }
  return null;
}

/**
 * Shared adapter factory for all agents using the Pi v3 JSONL session schema
 * (`omp`, `stepcode`, `raft`, `cindy`).
 */
export function createPiJsonlFamilyAdapter(config: PiFamilyAdapterConfig): HarnessAdapter {
  const parseRetagged = (filePath: string, options?: ExportSessionOptions) => {
    const parsed = parsePiSessionFile(filePath, options);
    const turns = parsed.turns.map((turn) => ({
      ...turn,
      sourceHarness: config.id,
    }));
    const firstUser = turns.find((t) => t.role === "user")?.content ?? null;
    let title = parsed.title;
    if (title.startsWith("Pi Session ")) {
      const extraTitle = extractExtraPiTitle(filePath);
      title = deriveSessionTitle([extraTitle, firstUser], config.displayName, parsed.sessionId);
    }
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
          parentConversationId: parsed.parentSession,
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
      if (
        !config.nativeRestoreSessionsDir ||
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
      const tsPrefix = formatPiTimestampForFilename(
        snapshot.meta.createdAt || new Date().toISOString(),
      );
      const targetFile = join(
        config.nativeRestoreSessionsDir,
        encodePiProjectPath(targetCwd),
        `${tsPrefix}_${sessionId}.jsonl`,
      );

      if (existsSync(targetFile) && !options.force) {
        throw new Error(
          `${config.displayName} session file already exists at "${targetFile}". Pass --force to overwrite it safely.`,
        );
      }

      writePiNativeJsonl(targetFile, sessionId, targetCwd, snapshot);
      const launchCommand = config.cliCommand
        ? `cd ${JSON.stringify(targetCwd)} && ${config.cliCommand} --session ${JSON.stringify(targetFile)}`
        : `Open ${config.displayName} with session file ${targetFile}.`;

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

export function createOmpAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const ompDir = join(ctx.homeDir, ".omp");
  const agentDir = join(ompDir, "agent");
  const mainSessionsDir = join(agentDir, "sessions");
  const profilesDir = join(ompDir, "profiles");
  const xdgSessionsDir = join(resolveXdgDataHome(ctx), "omp", "sessions");

  const getSessionRoots = (): string[] => {
    const roots = [mainSessionsDir, xdgSessionsDir];
    if (existsSync(profilesDir)) {
      try {
        for (const entry of readdirSync(profilesDir, { withFileTypes: true })) {
          if (entry.isDirectory()) {
            roots.push(join(profilesDir, entry.name, "agent", "sessions"));
          }
        }
      } catch {
        // ignore
      }
    }
    return roots;
  };

  return createPiJsonlFamilyAdapter({
    id: "omp",
    displayName: "oh-my-pi",
    nativeRestoreSessionsDir: mainSessionsDir,
    cliCommand: "omp",
    findSessionFiles: () =>
      getSessionRoots().flatMap((dir) => walkFiles(dir, (_abs, name) => name.endsWith(".jsonl"), 5)),
    async detect(): Promise<HarnessDetectionResult> {
      for (const candidate of [mainSessionsDir, agentDir, xdgSessionsDir, profilesDir]) {
        if (existsSync(candidate)) {
          return {
            harness: "omp",
            displayName: "oh-my-pi",
            detected: true,
            dataDir: candidate,
          };
        }
      }
      const bin = findBinary("omp", ctx);
      if (bin) {
        return {
          harness: "omp",
          displayName: "oh-my-pi",
          detected: true,
          dataDir: existsSync(ompDir) ? ompDir : bin,
        };
      }
      return {
        harness: "omp",
        displayName: "oh-my-pi",
        detected: false,
        dataDir: null,
      };
    },
  });
}

export function createStepCodeAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const envDir = ctx.env.STEP_CODING_AGENT_DIR?.trim()
    ? resolve(ctx.env.STEP_CODING_AGENT_DIR.trim())
    : null;
  const defaultRoot = join(ctx.homeDir, ".stepcode");
  const defaultAgentDir = join(defaultRoot, "agent");

  const getSessionRoots = (): string[] => {
    const roots: string[] = [];
    if (envDir) {
      roots.push(join(envDir, "sessions"));
      roots.push(join(envDir, "agent", "sessions"));
    }
    roots.push(join(defaultAgentDir, "sessions"));
    return Array.from(new Set(roots));
  };

  const primarySessionsDir = envDir ? join(envDir, "sessions") : join(defaultAgentDir, "sessions");

  return createPiJsonlFamilyAdapter({
    id: "stepcode",
    displayName: "StepCode",
    nativeRestoreSessionsDir: primarySessionsDir,
    findSessionFiles: () =>
      getSessionRoots().flatMap((dir) => walkFiles(dir, (_abs, name) => name.endsWith(".jsonl"), 5)),
    // Strictly directory-only detection to avoid colliding with Smallstep's `step` binary!
    async detect(): Promise<HarnessDetectionResult> {
      const candidates = [
        ...(envDir ? [join(envDir, "sessions"), envDir] : []),
        join(defaultAgentDir, "sessions"),
        defaultAgentDir,
      ];
      for (const candidate of candidates) {
        if (existsSync(candidate)) {
          return {
            harness: "stepcode",
            displayName: "StepCode",
            detected: true,
            dataDir: candidate,
          };
        }
      }
      return {
        harness: "stepcode",
        displayName: "StepCode",
        detected: false,
        dataDir: null,
      };
    },
  });
}

export function createRaftAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const slockHome = ctx.env.SLOCK_HOME?.trim()
    ? resolve(ctx.env.SLOCK_HOME.trim())
    : join(ctx.homeDir, ".slock");
  const agentsDir = join(slockHome, "agents");

  const findSessionFiles = (): string[] => {
    if (!existsSync(agentsDir)) return [];
    const files: string[] = [];
    let entries;
    try {
      entries = readdirSync(agentsDir, { withFileTypes: true });
    } catch {
      return [];
    }
    for (const entry of entries) {
      if (!entry.isDirectory()) continue;
      for (const sub of [".pi-sessions", ".builtin-sessions"]) {
        const sessDir = join(agentsDir, entry.name, sub);
        if (existsSync(sessDir)) {
          files.push(...walkFiles(sessDir, (_abs, name) => name.endsWith(".jsonl"), 4));
        }
      }
    }
    return files;
  };

  return createPiJsonlFamilyAdapter({
    id: "raft",
    displayName: "Raft",
    findSessionFiles,
    async detect(): Promise<HarnessDetectionResult> {
      if (existsSync(agentsDir)) {
        return {
          harness: "raft",
          displayName: "Raft",
          detected: true,
          dataDir: agentsDir,
        };
      }
      return {
        harness: "raft",
        displayName: "Raft",
        detected: false,
        dataDir: null,
      };
    },
  });
}

export function createCindyAdapter(options?: AdapterRuntimeOptions): HarnessAdapter {
  const ctx = resolveAdapterEnv(options);
  const appDataDirs = resolveAppDataDirs(ctx, ["Cindy", "CindyGlobal"]);

  const getSessionRoots = (): string[] =>
    appDataDirs.map((dir) => join(dir, "pi-agent-home", "sessions"));

  return createPiJsonlFamilyAdapter({
    id: "cindy",
    displayName: "Cindy",
    findSessionFiles: () =>
      getSessionRoots().flatMap((dir) => walkFiles(dir, (_abs, name) => name.endsWith(".jsonl"), 4)),
    async detect(): Promise<HarnessDetectionResult> {
      for (const appDir of appDataDirs) {
        const piHome = join(appDir, "pi-agent-home");
        if (existsSync(join(piHome, "sessions"))) {
          return {
            harness: "cindy",
            displayName: "Cindy",
            detected: true,
            dataDir: join(piHome, "sessions"),
          };
        }
        if (existsSync(piHome)) {
          return {
            harness: "cindy",
            displayName: "Cindy",
            detected: true,
            dataDir: piHome,
          };
        }
      }
      const macApp = findMacApp(["Cindy.app", "CindyGlobal.app"], ctx);
      if (macApp) {
        return {
          harness: "cindy",
          displayName: "Cindy",
          detected: true,
          dataDir: appDataDirs.find((d) => existsSync(d)) ?? macApp,
        };
      }
      return {
        harness: "cindy",
        displayName: "Cindy",
        detected: false,
        dataDir: null,
      };
    },
  });
}
