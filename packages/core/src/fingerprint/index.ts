import { existsSync, realpathSync } from "node:fs";
import { homedir } from "node:os";
import { basename, resolve } from "node:path";
import { shortHash, slugify } from "../utils/hash.ts";
import { GLOBAL_PROJECT_FINGERPRINT } from "../utils/paths.ts";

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

export async function inspectGitProject(dir: string): Promise<GitProjectInfo | null> {
  if (!existsSync(dir)) {
    return null;
  }

  const repoRootRaw = await runGitProbe(dir, ["rev-parse", "--show-toplevel"]);
  if (!repoRootRaw) {
    return null;
  }

  let repoRoot = resolve(repoRootRaw);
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

export async function resolveProjectIdentity(cwd?: string | null): Promise<ProjectIdentity> {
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

  let resolvedCwd = resolve(cwd);
  if (existsSync(resolvedCwd)) {
    try {
      resolvedCwd = realpathSync(resolvedCwd);
    } catch {
      // Keep resolved path
    }
  }

  let home = resolve(homedir());
  try {
    home = realpathSync(home);
  } catch {
    // Keep resolved home
  }

  const gitInfo = await inspectGitProject(resolvedCwd);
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
