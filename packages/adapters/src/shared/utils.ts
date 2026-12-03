import { Database } from "bun:sqlite";
import {
  accessSync,
  constants,
  copyFileSync,
  existsSync,
  mkdtempSync,
  readdirSync,
  realpathSync,
  rmSync,
  statSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { delimiter, join, resolve } from "node:path";
import {
  type AppendTurnInput,
  type HarnessType,
  type HistoricalSessionSnapshot,
  isMacOsTccProtectedPath,
  materializeHandoffBundle,
  type TokenUsage,
} from "@huma/core";
import type { RestoreSessionOptions, RestoreSessionResult } from "../types.ts";

export interface AdapterRuntimeOptions {
  homeDir?: string;
  env?: Record<string, string | undefined>;
  platform?: NodeJS.Platform;
  applicationsDirs?: string[];
}

export interface ResolvedAdapterEnv {
  homeDir: string;
  env: Record<string, string | undefined>;
  platform: NodeJS.Platform;
  isIsolatedHome: boolean;
  applicationsDirs: string[];
}

/**
 * Resolves home directory, environment variables, platform, and macOS application probe paths.
 * When `options.homeDir` points to a non-default sandbox directory and `options.env` /
 * `options.applicationsDirs` are omitted, host environment variables, host PATH binaries,
 * and `/Applications` are isolated so tests remain 100% hermetic.
 */
export function resolveAdapterEnv(options?: AdapterRuntimeOptions): ResolvedAdapterEnv {
  const hostHome = resolve(homedir());
  const homeDir = options?.homeDir ? resolve(options.homeDir) : hostHome;
  const isIsolatedHome = Boolean(options?.homeDir && homeDir !== hostHome);
  const env = options?.env ?? (isIsolatedHome ? {} : process.env);
  const platform = options?.platform ?? process.platform;
  const applicationsDirs =
    options?.applicationsDirs ??
    (isIsolatedHome
      ? [join(homeDir, "Applications")]
      : platform === "darwin"
        ? ["/Applications", join(homeDir, "Applications")]
        : []);

  return {
    homeDir,
    env,
    platform,
    isIsolatedHome,
    applicationsDirs,
  };
}

export function resolveXdgDataHome(ctx: ResolvedAdapterEnv): string {
  const raw = ctx.env.XDG_DATA_HOME?.trim();
  return raw ? resolve(raw) : join(ctx.homeDir, ".local", "share");
}

export function resolveXdgConfigHome(ctx: ResolvedAdapterEnv): string {
  const raw = ctx.env.XDG_CONFIG_HOME?.trim();
  return raw ? resolve(raw) : join(ctx.homeDir, ".config");
}

/**
 * Resolves cross-platform AppData directories for desktop applications
 * (macOS `~/Library/Application Support/<name>`, Windows `%APPDATA%`/`%LOCALAPPDATA%`,
 * Linux `$XDG_CONFIG_HOME`/`~/.config` & `$XDG_DATA_HOME`/`~/.local/share`).
 */
export function resolveAppDataDirs(ctx: ResolvedAdapterEnv, appNames: string[]): string[] {
  const dirs: string[] = [];
  const pushUnique = (p: string) => {
    const abs = resolve(p);
    if (!dirs.includes(abs)) {
      dirs.push(abs);
    }
  };

  for (const name of appNames) {
    if (ctx.platform === "darwin") {
      pushUnique(join(ctx.homeDir, "Library", "Application Support", name));
      pushUnique(join(resolveXdgConfigHome(ctx), name));
    } else if (ctx.platform === "win32") {
      const appData = ctx.env.APPDATA?.trim() || join(ctx.homeDir, "AppData", "Roaming");
      const localAppData = ctx.env.LOCALAPPDATA?.trim() || join(ctx.homeDir, "AppData", "Local");
      pushUnique(join(appData, name));
      pushUnique(join(localAppData, name));
    } else {
      pushUnique(join(resolveXdgConfigHome(ctx), name));
      pushUnique(join(resolveXdgDataHome(ctx), name));
      pushUnique(join(ctx.homeDir, "Library", "Application Support", name));
    }
  }

  return dirs;
}

function isExecutableFile(absPath: string, platform: NodeJS.Platform): boolean {
  try {
    const st = statSync(absPath);
    if (!st.isFile()) return false;
    if (platform === "win32") return true;
    accessSync(absPath, constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

/**
 * Probes PATH (and common user/Homebrew tool directories when running against the real host home)
 * for an executable binary. Completely hermetic when `ctx.isIsolatedHome` is true.
 */
export function findBinary(binName: string, ctx: ResolvedAdapterEnv): string | null {
  const searchDirs: string[] = [];
  const rawPath = ctx.env.PATH ?? ctx.env.Path ?? "";
  if (rawPath) {
    for (const part of rawPath.split(delimiter)) {
      const trimmed = part.trim();
      if (trimmed && !searchDirs.includes(trimmed)) {
        searchDirs.push(trimmed);
      }
    }
  }

  const localBin = join(ctx.homeDir, ".local", "bin");
  if (!searchDirs.includes(localBin)) {
    searchDirs.push(localBin);
  }

  if (!ctx.isIsolatedHome) {
    const extraDirs = [
      join(ctx.homeDir, ".bun", "bin"),
      join(ctx.homeDir, ".npm-global", "bin"),
      join(ctx.homeDir, ".volta", "bin"),
      "/opt/homebrew/bin",
      "/usr/local/bin",
    ];
    for (const d of extraDirs) {
      if (!searchDirs.includes(d)) {
        searchDirs.push(d);
      }
    }
  }

  const exts = ctx.platform === "win32" ? [".exe", ".cmd", ".bat", ""] : [""];
  for (const dir of searchDirs) {
    for (const ext of exts) {
      const candidate = join(dir, `${binName}${ext}`);
      if (isExecutableFile(candidate, ctx.platform)) {
        return candidate;
      }
    }
  }

  return null;
}

/**
 * Checks whether any macOS `.app` bundle exists under `ctx.applicationsDirs`.
 */
export function findMacApp(appBundleNames: string[], ctx: ResolvedAdapterEnv): string | null {
  for (const appDir of ctx.applicationsDirs) {
    for (const appName of appBundleNames) {
      const candidate = join(appDir, appName);
      if (existsSync(candidate)) {
        return candidate;
      }
    }
  }
  return null;
}

export function canonicalizePath(p: string): string {
  const abs = resolve(p);
  if (isMacOsTccProtectedPath(abs)) {
    return abs;
  }
  try {
    return realpathSync(abs);
  } catch {
    return abs;
  }
}

function normalizeComparablePath(p: string): string {
  const slashNorm = canonicalizePath(p).replace(/\\/g, "/");
  const trimmed = slashNorm.length > 1 ? slashNorm.replace(/\/+$/, "") : slashNorm;
  return process.platform === "win32" ? trimmed.toLowerCase() : trimmed;
}

export function pathsMatchProject(
  candidatePath: string | null | undefined,
  targetProjectPath: string,
): boolean {
  if (!candidatePath) return false;
  const candidate = normalizeComparablePath(candidatePath);
  const target = normalizeComparablePath(targetProjectPath);
  return (
    candidate === target ||
    target.startsWith(`${candidate}/`) ||
    candidate.startsWith(`${target}/`)
  );
}

/**
 * Normalizes ISO strings, Unix seconds, Unix milliseconds, or Unix microseconds/nanoseconds
 * into a canonical ISO-8601 UTC string.
 */
export function normalizeTimestamp(raw: unknown): string | null {
  if (typeof raw === "number" && Number.isFinite(raw) && raw > 0) {
    let ms = raw;
    if (raw > 1e16) {
      ms = Math.floor(raw / 1e6);
    } else if (raw > 1e13) {
      ms = Math.floor(raw / 1e3);
    } else if (raw < 1e11) {
      ms = raw * 1000;
    }
    const d = new Date(ms);
    return Number.isNaN(d.getTime()) ? null : d.toISOString();
  }
  if (typeof raw === "string") {
    const trimmed = raw.trim();
    if (!trimmed) return null;
    if (/^\d+(?:\.\d+)?$/.test(trimmed)) {
      return normalizeTimestamp(Number(trimmed));
    }
    const isoCandidate =
      trimmed.includes(" ") && !trimmed.includes("T") ? trimmed.replace(" ", "T") : trimmed;
    const d = new Date(isoCandidate);
    return Number.isNaN(d.getTime()) ? null : d.toISOString();
  }
  return null;
}

export function extractTextFromUnknown(val: unknown): string {
  if (typeof val === "string") return val;
  if (Array.isArray(val)) {
    return val
      .map((item) => {
        if (typeof item === "string") return item;
        if (item && typeof item === "object") {
          const rec = item as Record<string, unknown>;
          if (typeof rec.text === "string") return rec.text;
          if (typeof rec.content === "string") return rec.content;
          if (typeof rec.value === "string") return rec.value;
          if (Array.isArray(rec.parts)) return extractTextFromUnknown(rec.parts);
        }
        return "";
      })
      .filter((s) => s.trim().length > 0)
      .join("\n\n");
  }
  if (val && typeof val === "object") {
    const rec = val as Record<string, unknown>;
    if (typeof rec.text === "string") return rec.text;
    if (typeof rec.content === "string") return rec.content;
    if (Array.isArray(rec.content)) return extractTextFromUnknown(rec.content);
    if (Array.isArray(rec.parts)) return extractTextFromUnknown(rec.parts);
  }
  return "";
}

export function normalizeUsage(raw: unknown): TokenUsage | undefined {
  if (!raw || typeof raw !== "object") return undefined;
  const r = raw as Record<string, unknown>;
  const num = (...keys: string[]): number | undefined => {
    for (const k of keys) {
      const v = r[k];
      if (typeof v === "number" && Number.isFinite(v) && v >= 0) {
        return Math.floor(v);
      }
    }
    return undefined;
  };

  const inputTokens = num(
    "inputTokens",
    "input_tokens",
    "promptTokens",
    "prompt_tokens",
    "promptTokenCount",
    "input",
  );
  const outputTokens = num(
    "outputTokens",
    "output_tokens",
    "completionTokens",
    "completion_tokens",
    "candidatesTokenCount",
    "output",
  );
  let cacheReadTokens = num(
    "cacheReadTokens",
    "cache_read_tokens",
    "cache_read_input_tokens",
    "cachedContentTokenCount",
    "cacheRead",
    "cached",
  );
  if (cacheReadTokens === undefined && r.cache && typeof r.cache === "object") {
    const cacheRec = r.cache as Record<string, unknown>;
    if (typeof cacheRec.read === "number" && Number.isFinite(cacheRec.read) && cacheRec.read >= 0) {
      cacheReadTokens = Math.floor(cacheRec.read);
    }
  }
  const totalTokens =
    num("totalTokens", "total_tokens", "totalTokenCount", "total") ??
    (inputTokens !== undefined || outputTokens !== undefined
      ? (inputTokens ?? 0) + (outputTokens ?? 0)
      : undefined);

  if (
    inputTokens === undefined &&
    outputTokens === undefined &&
    cacheReadTokens === undefined &&
    totalTokens === undefined
  ) {
    return undefined;
  }

  return {
    inputTokens,
    outputTokens,
    cacheReadTokens,
    totalTokens,
  };
}

export function deriveSessionTitle(
  candidates: Array<string | null | undefined>,
  fallbackPrefix: string,
  sessionId: string,
): string {
  for (const candidate of candidates) {
    if (typeof candidate === "string") {
      const firstLine = candidate.split(/\r?\n/)[0]?.trim() ?? "";
      if (firstLine.length > 0) {
        return firstLine.length > 72 ? `${firstLine.slice(0, 71)}…` : firstLine;
      }
    }
  }
  return `${fallbackPrefix} Session ${sessionId.slice(0, 8)}`;
}

export function synthesizeMarkdownContext(params: {
  harness: HarnessType;
  title: string;
  sessionId: string;
  projectPath: string | null;
  modelsUsed: string[];
  turns: AppendTurnInput[];
}): string {
  const lines: string[] = [
    `# ${params.title}`,
    "",
    `- **Source Harness**: \`${params.harness}\``,
    `- **Session ID**: \`${params.sessionId}\``,
  ];
  if (params.projectPath) {
    lines.push(`- **Workspace**: \`${params.projectPath}\``);
  }
  if (params.modelsUsed.length > 0) {
    lines.push(`- **Models**: ${params.modelsUsed.map((m) => `\`${m}\``).join(", ")}`);
  }
  lines.push(`- **Captured Turns**: ${params.turns.length}`);

  const userTurns = params.turns.filter((t) => t.role === "user" && t.content.trim().length > 0);
  if (userTurns.length > 0) {
    lines.push("", "## User Requests");
    for (const u of userTurns.slice(-10)) {
      const compact = u.content.replace(/\s+/g, " ").trim();
      lines.push(`- [#${String(u.sequence ?? 0).padStart(4, "0")}] ${compact.slice(0, 240)}`);
    }
  }
  lines.push("");
  return lines.join("\n");
}

export function createHandoffRestore(params: {
  harness: HarnessType;
  displayName: string;
  snapshot: HistoricalSessionSnapshot;
  options: RestoreSessionOptions;
  cliCommand?: string;
  launchCommandBuilder?: (handoffPath: string, targetCwd: string) => string;
}): RestoreSessionResult {
  const handoffBundle = materializeHandoffBundle(params.options.paths, params.snapshot, {
    outDir: params.options.outDir,
    targetHarness: params.harness,
  });
  const targetCwd = resolve(params.options.targetProjectPath ?? process.cwd());
  const launchCommand = params.launchCommandBuilder
    ? params.launchCommandBuilder(handoffBundle.handoffPath, targetCwd)
    : params.cliCommand
      ? `cd ${JSON.stringify(targetCwd)} && ${params.cliCommand} "Read ${handoffBundle.handoffPath} and continue the restored session."`
      : `Open ${handoffBundle.handoffPath} in ${params.displayName} to continue.`;

  return {
    harness: params.harness,
    mode: "handoff",
    handoffBundle,
    launchCommand,
    instructions: [
      `Materialized ${params.displayName} handoff at ${handoffBundle.handoffPath}`,
      `Continue with: ${launchCommand}`,
    ].join("\n"),
  };
}

/**
 * Strictly read-only SQLite helper. Attempts `{ readonly: true }` directly and, if the live DB
 * is WAL-locked or unreadable in-place, falls back to reading a temporary snapshot copy (+ WAL/SHM).
 * All errors are caught and return `fallback` so locked or schema-variant DBs never crash `list`/`commit`.
 */
export function withReadonlySqlite<T>(dbPath: string, fn: (db: Database) => T, fallback: T): T {
  if (!existsSync(dbPath)) {
    return fallback;
  }
  try {
    const db = new Database(dbPath, { readonly: true });
    try {
      try {
        db.exec("PRAGMA busy_timeout = 1500;");
      } catch {
        // Some strict readonly mounts reject PRAGMA writes; safe to ignore
      }
      return fn(db);
    } finally {
      db.close();
    }
  } catch {
    let snapDir: string | null = null;
    try {
      snapDir = mkdtempSync(join(tmpdir(), "huma-ro-sqlite-"));
      const dstDb = join(snapDir, "snapshot.sqlite");
      copyFileSync(dbPath, dstDb);
      for (const suffix of ["-wal", "-shm"]) {
        const sidecar = `${dbPath}${suffix}`;
        if (existsSync(sidecar)) {
          try {
            copyFileSync(sidecar, `${dstDb}${suffix}`);
          } catch {
            // ignore missing/locked sidecar
          }
        }
      }
      const db = new Database(dstDb, { readonly: true });
      try {
        return fn(db);
      } finally {
        db.close();
      }
    } catch {
      return fallback;
    } finally {
      if (snapDir) {
        try {
          rmSync(snapDir, { recursive: true, force: true });
        } catch {
          // ignore cleanup failures
        }
      }
    }
  }
}

export function listSqliteTables(db: Database): Set<string> {
  try {
    const rows = db
      .query<{ name: string }, []>(
        "SELECT name FROM sqlite_master WHERE type IN ('table', 'view')",
      )
      .all();
    return new Set(rows.map((r) => r.name));
  } catch {
    return new Set();
  }
}

export function listSqliteColumns(db: Database, tableName: string): Set<string> {
  if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(tableName)) {
    return new Set();
  }
  try {
    const rows = db.query<{ name: string }, []>(`PRAGMA table_info(${tableName})`).all();
    return new Set(rows.map((r) => r.name));
  } catch {
    return new Set();
  }
}

/**
 * Recursively collects files under `rootDir` matching `predicate`, safely skipping unreadable dirs.
 */
export function walkFiles(
  rootDir: string,
  predicate: (absPath: string, entryName: string) => boolean,
  maxDepth = 8,
): string[] {
  if (!existsSync(rootDir)) return [];
  const results: string[] = [];

  const visit = (dir: string, depth: number): void => {
    if (depth > maxDepth) return;
    let entries;
    try {
      entries = readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      const absPath = join(dir, entry.name);
      if (entry.isFile()) {
        if (predicate(absPath, entry.name)) {
          results.push(absPath);
        }
      } else if (entry.isDirectory()) {
        visit(absPath, depth + 1);
      }
    }
  };

  visit(rootDir, 0);
  return results;
}

export function safeStatMtimeIso(filePath: string): string {
  try {
    return statSync(filePath).mtime.toISOString();
  } catch {
    return new Date().toISOString();
  }
}
