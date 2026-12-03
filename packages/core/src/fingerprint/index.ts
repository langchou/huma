import { existsSync, realpathSync } from "node:fs";
import { homedir } from "node:os";
import { basename, posix, resolve } from "node:path";
import { shortHash, slugify } from "../utils/hash.ts";
import { GLOBAL_PROJECT_FINGERPRINT } from "../utils/paths.ts";

export const PROJECT_IDENTITY_CACHE_TTL_MS = 60_000;

const MACOS_TCC_PROTECTED_SUBDIRS = [
  "Desktop",
  "Documents",
  "Downloads",
  "Library/Mobile Documents",
] as const;

function normalizeMacLexicalPath(input: string, normalizedHome: string): string {
  const trimmed = input.trim().replace(/\\/g, "/");
  if (!trimmed) {
    return "";
  }
  let expanded = trimmed;
  if (expanded === "~") {
    expanded = normalizedHome;
  } else if (expanded.startsWith("~/")) {
    expanded = `${normalizedHome}/${expanded.slice(2)}`;
  }

  let abs: string;
  if (expanded.startsWith("/")) {
    abs = expanded;
  } else {
    const cwdPosix = process.cwd().replace(/\\/g, "/");
    abs = posix.resolve(cwdPosix.startsWith("/") ? cwdPosix : `/${cwdPosix}`, expanded);
  }

  let normalized = posix.normalize(abs);
  if (normalized.toLowerCase().startsWith("/system/volumes/data/")) {
    normalized = normalized.slice("/system/volumes/data".length);
  }
  if (normalized.length > 1 && normalized.endsWith("/")) {
    normalized = normalized.replace(/\/+$/, "");
  }
  return normalized;
}

/**
 * Pure lexical check (ZERO filesystem syscalls) determining whether `targetPath` lies inside
 * a macOS TCC-protected user folder (`~/Desktop`, `~/Documents`, `~/Downloads`, or
 * `~/Library/Mobile Documents`).
 *
 * Probing these directories via `existsSync`, `realpathSync`, `stat`, `readdir`, or `git -C`
 * triggers macOS TCC permission popups (e.g. `"Huma.app wants to access files in your Documents folder"`).
 */
export function isMacOsTccProtectedPath(
  targetPath: string,
  homeDir?: string,
  platform: NodeJS.Platform = process.platform,
): boolean {
  if (platform !== "darwin") {
    return false;
  }
  if (!targetPath || targetPath.trim().length === 0) {
    return false;
  }

  const rawHome = (homeDir ?? homedir()).trim().replace(/\\/g, "/");
  if (!rawHome) {
    return false;
  }
  let normalizedHome = posix.normalize(rawHome.startsWith("/") ? rawHome : `/${rawHome}`);
  if (normalizedHome.toLowerCase().startsWith("/system/volumes/data/")) {
    normalizedHome = normalizedHome.slice("/system/volumes/data".length);
  }
  if (normalizedHome.length > 1 && normalizedHome.endsWith("/")) {
    normalizedHome = normalizedHome.replace(/\/+$/, "");
  }

  const normalizedTarget = normalizeMacLexicalPath(targetPath, normalizedHome);
  if (!normalizedTarget) {
    return false;
  }

  const lowerTarget = normalizedTarget.toLowerCase();
  const lowerHome = normalizedHome.toLowerCase();

  for (const subdir of MACOS_TCC_PROTECTED_SUBDIRS) {
    const lowerProtected = `${lowerHome}/${subdir.toLowerCase()}`;
    if (lowerTarget === lowerProtected || lowerTarget.startsWith(`${lowerProtected}/`)) {
      return true;
    }
  }

  return false;
}

export interface GitProjectInfo {
  repoRoot: string;
  rootCommit: string | null;
  rawRemoteUrl: string | null;
  normalizedRemoteUrl: string | null;
  headCommitSha: string | null;
  branch: string | null;
}

export interface ProjectIdentity {
  fingerprint: string;
  name: string;
  kind: "git" | "directory" | "global";
  rootPath: string | null;
  gitRootCommit: string | null;
  gitRemoteUrl: string | null;
  rawGitRemoteUrl: string | null;
  codeCommitSha: string | null;
  codeBranch: string | null;
}

/**
 * Normalizes a Git remote URL into a canonical host/path identifier so SSH, HTTPS,
 * credentials, ports, `.git` suffixes, and casing differences resolve identically
 * across machines.
 *
 * Examples:
 * - `git@github.com:User/Repo.git` -> `github.com/user/repo`
 * - `https://token@github.com/User/Repo.git/` -> `github.com/user/repo`
 * - `ssh://git@gitlab.com:22/Group/Sub/Repo.git` -> `gitlab.com/group/sub/repo`
 */
export function normalizeGitRemoteUrl(rawUrl: string | null | undefined): string | null {
  if (!rawUrl) {
    return null;
  }
  const trimmed = rawUrl.trim();
  if (trimmed.length === 0) {
    return null;
  }

  // Handle file:// URLs or local filesystem paths
  if (trimmed.startsWith("file://")) {
    const cleanedPath = trimmed
      .slice("file://".length)
      .replace(/\/+$/, "")
      .replace(/\.git$/i, "");
    return `file://${cleanedPath}`;
  }

  // Handle SCP-like syntax: [user@]host:path/to/repo.git
  const scpMatch = /^(?:[^@/\s]+@)?([a-zA-Z0-9.-]+):([^/\s].*)$/.exec(trimmed);
  if (scpMatch && !trimmed.includes("://")) {
    const host = scpMatch[1]!.toLowerCase();
    const repoPath = scpMatch[2]!
      .replace(/^\/+/, "")
      .replace(/\/+$/, "")
      .replace(/\.git$/i, "")
      .toLowerCase();
    return `${host}/${repoPath}`;
  }

  // Handle standard URLs (https://, http://, ssh://, git://)
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(trimmed)) {
    try {
      const parsed = new URL(trimmed);
      const host = parsed.hostname.toLowerCase();
      const defaultPort =
        (parsed.protocol === "https:" && parsed.port === "443") ||
        (parsed.protocol === "http:" && parsed.port === "80") ||
        (parsed.protocol === "ssh:" && parsed.port === "22") ||
        (parsed.protocol === "git:" && parsed.port === "9418");
      const portSuffix = parsed.port && !defaultPort ? `:${parsed.port}` : "";
      const repoPath = parsed.pathname
        .replace(/^\/+/, "")
        .replace(/\/+$/, "")
        .replace(/\.git$/i, "")
        .toLowerCase();
      return repoPath.length > 0 ? `${host}${portSuffix}/${repoPath}` : `${host}${portSuffix}`;
    } catch {
      // Fall through to local/raw normalization
    }
  }

  // Local path remote (e.g. /tmp/origin.git or ../bare.git)
  return `local:${trimmed.replace(/\/+$/, "").replace(/\.git$/i, "")}`;
}

export function extractProjectName(options: {
  normalizedRemoteUrl?: string | null;
  rootPath?: string | null;
}): string {
  if (options.normalizedRemoteUrl && !options.normalizedRemoteUrl.startsWith("local:")) {
    const clean = options.normalizedRemoteUrl.replace(/^file:\/\//, "");
    const parts = clean.split("/").filter(Boolean);
    const last = parts[parts.length - 1];
    if (last) {
      return last;
    }
  }
  if (options.rootPath) {
    const base = basename(options.rootPath);
    if (base && base !== "/") {
      return base;
    }
  }
  return "project";
}

export interface FingerprintInput {
  name: string;
  gitRootCommit?: string | null;
  gitRemoteUrl?: string | null;
  localPath?: string | null;
}

export function computeProjectFingerprint(input: FingerprintInput): string {
  const normalizedRemote = normalizeGitRemoteUrl(input.gitRemoteUrl);
  const rootCommit = input.gitRootCommit?.trim() || null;

  let seed: string | null = null;
  if (rootCommit && normalizedRemote) {
    seed = `huma:v1:git:${rootCommit}:${normalizedRemote}`;
  } else if (rootCommit) {
    seed = `huma:v1:root:${rootCommit}`;
  } else if (normalizedRemote) {
    seed = `huma:v1:remote:${normalizedRemote}`;
  } else if (input.localPath) {
    seed = `huma:v1:dir:${resolve(input.localPath)}`;
  }

  if (!seed) {
    return GLOBAL_PROJECT_FINGERPRINT;
  }

  const nameSlug = slugify(input.name, "project", 32);
  return `${nameSlug}-${shortHash(seed, 12)}`;
}

async function runGitProbe(cwd: string, args: string[]): Promise<string | null> {
  try {
    const proc = Bun.spawn(["git", "-C", cwd, ...args], {
      stdout: "pipe",
      stderr: "pipe",
    });
    const exitCode = await proc.exited;
    if (exitCode !== 0) {
      return null;
    }
    const text = (await new Response(proc.stdout).text()).trim();
    return text.length > 0 ? text : null;
  } catch {
    return null;
  }
}

export interface InspectGitProjectOptions {
  homeDir?: string;
  platform?: NodeJS.Platform;
}

export async function inspectGitProject(
  dir: string,
  options?: InspectGitProjectOptions,
): Promise<GitProjectInfo | null> {
  const effectivePlatform = options?.platform ?? process.platform;
  const effectiveHome = options?.homeDir ?? homedir();
  if (isMacOsTccProtectedPath(dir, effectiveHome, effectivePlatform)) {
    return null;
  }

  if (!existsSync(dir)) {
    return null;
  }

  const repoRootRaw = await runGitProbe(dir, ["rev-parse", "--show-toplevel"]);
  if (!repoRootRaw) {
    return null;
  }

  let repoRoot = resolve(repoRootRaw);
  if (isMacOsTccProtectedPath(repoRoot, effectiveHome, effectivePlatform)) {
    return null;
  }
  try {
    repoRoot = realpathSync(repoRoot);
  } catch {
    // Keep resolved path
  }

  // Root commit(s): sorted so multi-root repos remain deterministic
  const rootCommitsRaw = await runGitProbe(repoRoot, ["rev-list", "--max-parents=0", "HEAD"]);
  let rootCommit: string | null = null;
  if (rootCommitsRaw) {
    const roots = rootCommitsRaw
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean)
      .sort();
    rootCommit = roots[0] ?? null;
  }

  // Prefer "origin", fallback to alphabetically first remote
  let rawRemoteUrl = await runGitProbe(repoRoot, ["remote", "get-url", "origin"]);
  if (!rawRemoteUrl) {
    const remotesRaw = await runGitProbe(repoRoot, ["remote"]);
    if (remotesRaw) {
      const remotes = remotesRaw
        .split(/\r?\n/)
        .map((r) => r.trim())
        .filter(Boolean)
        .sort();
      if (remotes[0]) {
        rawRemoteUrl = await runGitProbe(repoRoot, ["remote", "get-url", remotes[0]]);
      }
    }
  }

  const headCommitSha = await runGitProbe(repoRoot, ["rev-parse", "HEAD"]);
  const branch = await runGitProbe(repoRoot, ["symbolic-ref", "--short", "HEAD"]);

  return {
    repoRoot,
    rootCommit,
    rawRemoteUrl,
    normalizedRemoteUrl: normalizeGitRemoteUrl(rawRemoteUrl),
    headCommitSha,
    branch,
  };
}

export interface ResolveProjectIdentityOptions {
  homeDir?: string;
  platform?: NodeJS.Platform;
  /** Cache TTL in milliseconds (default: 60_000). Set to `0` to bypass cache reads. */
  ttlMs?: number;
  /** Force bypass of the in-memory identity cache. */
  bypassCache?: boolean;
}

interface CachedIdentityEntry {
  identity: ProjectIdentity;
  expiresAt: number;
}

const projectIdentityCache = new Map<string, CachedIdentityEntry>();
const inFlightProjectIdentities = new Map<string, Promise<ProjectIdentity>>();
let projectIdentityComputeCount = 0;

/** Clears the in-memory `resolveProjectIdentity` TTL cache (useful in tests). */
export function clearProjectIdentityCache(): void {
  projectIdentityCache.clear();
  inFlightProjectIdentities.clear();
  projectIdentityComputeCount = 0;
}

/** Exposes internal cache metrics for diagnostics and unit tests. */
export function getProjectIdentityCacheStats(): {
  cachedEntries: number;
  inFlight: number;
  computations: number;
} {
  return {
    cachedEntries: projectIdentityCache.size,
    inFlight: inFlightProjectIdentities.size,
    computations: projectIdentityComputeCount,
  };
}

function resolveLexicalCwdForPlatform(
  cwd: string,
  homeDir: string,
  platform: NodeJS.Platform,
): string {
  if (platform === "darwin") {
    const normalizedHome = homeDir.trim().replace(/\\/g, "/").replace(/\/+$/, "") || "/";
    return normalizeMacLexicalPath(cwd, normalizedHome);
  }
  return resolve(cwd);
}

async function computeProjectIdentityUncached(
  cwd: string,
  effectiveHome: string,
  effectivePlatform: NodeJS.Platform,
): Promise<ProjectIdentity> {
  projectIdentityComputeCount += 1;

  const lexicalCwd = resolveLexicalCwdForPlatform(cwd, effectiveHome, effectivePlatform);

  // macOS TCC guard: NEVER call existsSync, realpathSync, or `git -C` on Desktop/Documents/Downloads/iCloud Drive!
  if (isMacOsTccProtectedPath(lexicalCwd, effectiveHome, effectivePlatform)) {
    const name = extractProjectName({ rootPath: lexicalCwd });
    const fingerprint = computeProjectFingerprint({
      name,
      localPath: lexicalCwd,
    });
    return {
      fingerprint,
      name,
      kind: "directory",
      rootPath: lexicalCwd,
      gitRootCommit: null,
      gitRemoteUrl: null,
      rawGitRemoteUrl: null,
      codeCommitSha: null,
      codeBranch: null,
    };
  }

  let resolvedCwd = resolve(cwd);
  if (existsSync(resolvedCwd)) {
    try {
      resolvedCwd = realpathSync(resolvedCwd);
    } catch {
      // Keep resolved path
    }
  }

  // Re-check after symlink resolution in case a non-TCC symlink pointed into a TCC-protected folder
  if (isMacOsTccProtectedPath(resolvedCwd, effectiveHome, effectivePlatform)) {
    const name = extractProjectName({ rootPath: resolvedCwd });
    const fingerprint = computeProjectFingerprint({
      name,
      localPath: resolvedCwd,
    });
    return {
      fingerprint,
      name,
      kind: "directory",
      rootPath: resolvedCwd,
      gitRootCommit: null,
      gitRemoteUrl: null,
      rawGitRemoteUrl: null,
      codeCommitSha: null,
      codeBranch: null,
    };
  }

  let home = resolve(effectiveHome);
  try {
    home = realpathSync(home);
  } catch {
    // Keep resolved home
  }

  const gitInfo = await inspectGitProject(resolvedCwd, {
    homeDir: effectiveHome,
    platform: effectivePlatform,
  });
  if (gitInfo) {
    const name = extractProjectName({
      normalizedRemoteUrl: gitInfo.normalizedRemoteUrl,
      rootPath: gitInfo.repoRoot,
    });
    const fingerprint = computeProjectFingerprint({
      name,
      gitRootCommit: gitInfo.rootCommit,
      gitRemoteUrl: gitInfo.rawRemoteUrl,
      localPath: gitInfo.repoRoot,
    });

    return {
      fingerprint,
      name,
      kind: "git",
      rootPath: gitInfo.repoRoot,
      gitRootCommit: gitInfo.rootCommit,
      gitRemoteUrl: gitInfo.normalizedRemoteUrl,
      rawGitRemoteUrl: gitInfo.rawRemoteUrl,
      codeCommitSha: gitInfo.headCommitSha,
      codeBranch: gitInfo.branch,
    };
  }

  // Treat home directory or filesystem root without git as _global
  if (resolvedCwd === home || resolvedCwd === "/") {
    return {
      fingerprint: GLOBAL_PROJECT_FINGERPRINT,
      name: "Global Sessions",
      kind: "global",
      rootPath: null,
      gitRootCommit: null,
      gitRemoteUrl: null,
      rawGitRemoteUrl: null,
      codeCommitSha: null,
      codeBranch: null,
    };
  }

  const name = extractProjectName({ rootPath: resolvedCwd });
  const fingerprint = computeProjectFingerprint({
    name,
    localPath: resolvedCwd,
  });

  return {
    fingerprint,
    name,
    kind: "directory",
    rootPath: resolvedCwd,
    gitRootCommit: null,
    gitRemoteUrl: null,
    rawGitRemoteUrl: null,
    codeCommitSha: null,
    codeBranch: null,
  };
}

export async function resolveProjectIdentity(
  cwd?: string | null,
  options?: ResolveProjectIdentityOptions,
): Promise<ProjectIdentity> {
  if (!cwd) {
    return {
      fingerprint: GLOBAL_PROJECT_FINGERPRINT,
      name: "Global Sessions",
      kind: "global",
      rootPath: null,
      gitRootCommit: null,
      gitRemoteUrl: null,
      rawGitRemoteUrl: null,
      codeCommitSha: null,
      codeBranch: null,
    };
  }

  const effectivePlatform = options?.platform ?? process.platform;
  const effectiveHome = options?.homeDir ?? homedir();
  const ttlMs = options?.ttlMs ?? PROJECT_IDENTITY_CACHE_TTL_MS;
  const lexicalCwd = resolveLexicalCwdForPlatform(cwd, effectiveHome, effectivePlatform);
  const cacheKey = `${effectivePlatform}\0${effectiveHome}\0${lexicalCwd}`;

  if (!options?.bypassCache && ttlMs > 0) {
    const cached = projectIdentityCache.get(cacheKey);
    if (cached && cached.expiresAt > Date.now()) {
      return cached.identity;
    }

    const inFlight = inFlightProjectIdentities.get(cacheKey);
    if (inFlight) {
      return inFlight;
    }
  }

  const pending = computeProjectIdentityUncached(cwd, effectiveHome, effectivePlatform)
    .then((identity) => {
      if (ttlMs > 0) {
        projectIdentityCache.set(cacheKey, {
          identity,
          expiresAt: Date.now() + ttlMs,
        });
      }
      return identity;
    })
    .finally(() => {
      if (inFlightProjectIdentities.get(cacheKey) === pending) {
        inFlightProjectIdentities.delete(cacheKey);
      }
    });

  if (!options?.bypassCache && ttlMs > 0) {
    inFlightProjectIdentities.set(cacheKey, pending);
  }

  return pending;
}
