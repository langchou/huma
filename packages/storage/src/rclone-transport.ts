import {
  accessSync,
  constants,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { delimiter, dirname, join, resolve } from "node:path";
import { type HumaRepository, resolveHumaHome } from "@huma/core";
import { stripAnsi } from "./cf-r2-store.ts";
import {
  type BundleManifest,
  type BundleManifestEntry,
  type BundleManifestRef,
  BundleManifestSchema,
  ObjectBundleTransport,
  type ObjectBundleTransportOptions,
} from "./object-bundle-transport.ts";
import {
  type ObjectReadResult,
  type ObjectWriteOptions,
  parseRemoteUrl,
  type RemoteObjectStore,
} from "./types.ts";

// Re-export legacy manifest aliases for backwards compatibility
export { BundleManifestSchema as RcloneManifestSchema };
export type RcloneManifest = BundleManifest;
export type RcloneManifestRef = BundleManifestRef;
export type RcloneManifestBundle = BundleManifestEntry;

export interface RcloneExecResult {
  exitCode: number;
  stdout: string;
  stderr: string;
}

export interface RcloneTransportOptions extends ObjectBundleTransportOptions {
  rcloneBin?: string;
  /** Optional writable working directory override for rclone child processes. */
  rcloneWorkDir?: string;
  /** Optional client-side AES-256-GCM encryption passphrase (inherited from ObjectBundleTransportOptions). */
  passphrase?: string;
}

function isFilesystemRoot(absPath: string): boolean {
  return absPath === "/" || dirname(absPath) === absPath;
}

function isWritableNonRootDir(dir: string): boolean {
  const abs = resolve(dir);
  const parent = dirname(abs);
  if (isFilesystemRoot(abs) || isFilesystemRoot(parent)) {
    return false;
  }
  try {
    mkdirSync(abs, { recursive: true });
    accessSync(abs, constants.W_OK);
    return true;
  } catch {
    return false;
  }
}

/**
 * Resolves and ensures a writable non-root working directory for `rclone` subprocesses.
 * macOS Finder launches `.app` bundles with `cwd = "/"`, which can break relative paths or
 * tool caches. This always resolves a guaranteed-writable non-root directory.
 */
export function resolveRcloneWorkDir(humaHomeOverride?: string): string {
  const candidates = [
    join(resolveHumaHome(humaHomeOverride), ".rclone-work"),
    join(tmpdir(), "huma-rclone-work"),
  ];
  for (const candidate of candidates) {
    if (isWritableNonRootDir(candidate)) {
      return resolve(candidate);
    }
  }
  const fallbackTmp = resolve(tmpdir());
  if (!isFilesystemRoot(fallbackTmp)) {
    try {
      mkdirSync(fallbackTmp, { recursive: true });
    } catch {
      // ignore
    }
  }
  return fallbackTmp;
}

function buildEnrichedPathDirs(
  baseEnv: Record<string, string | undefined>,
  homeDirOverride?: string,
  platform: NodeJS.Platform = process.platform,
): string[] {
  const dirs: string[] = [];
  const pushUnique = (dir: string | undefined) => {
    const trimmed = dir?.trim();
    if (trimmed && !dirs.includes(trimmed)) {
      dirs.push(trimmed);
    }
  };

  const rawPath = baseEnv.PATH ?? baseEnv.Path ?? "";
  for (const part of rawPath.split(delimiter)) {
    pushUnique(part);
  }

  const effectiveHome = homeDirOverride?.trim() || baseEnv.HOME?.trim() || homedir();
  pushUnique(join(effectiveHome, ".local", "bin"));
  pushUnique(join(effectiveHome, ".bun", "bin"));
  if (platform === "darwin") {
    pushUnique("/opt/homebrew/bin");
    pushUnique("/opt/homebrew/sbin");
    pushUnique("/usr/local/bin");
    pushUnique("/usr/bin");
    pushUnique("/bin");
  } else if (platform !== "win32") {
    pushUnique("/usr/local/bin");
    pushUnique("/usr/bin");
    pushUnique("/bin");
  }

  return dirs;
}

/**
 * Builds a clean, proxy-aware environment for `rclone` with enriched PATH (for Finder-launched
 * macOS `.app` bundles where `/opt/homebrew/bin` & `/usr/local/bin` are omitted) and ANSI disabled.
 */
export function buildRcloneEnv(
  baseEnv: Record<string, string | undefined> = process.env,
  options?: { homeDir?: string; platform?: NodeJS.Platform },
): Record<string, string | undefined> {
  const platform = options?.platform ?? process.platform;
  const enrichedPath = buildEnrichedPathDirs(baseEnv, options?.homeDir, platform).join(delimiter);
  return {
    ...baseEnv,
    PATH: enrichedPath,
    NO_COLOR: "1",
    FORCE_COLOR: "0",
  };
}

function isExecutableFile(absPath: string, platform: NodeJS.Platform): boolean {
  try {
    const st = statSync(absPath);
    if (!st.isFile()) {
      return false;
    }
    if (platform === "win32") {
      return true;
    }
    accessSync(absPath, constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

export interface FindRcloneBinaryOptions {
  explicitBin?: string;
  env?: Record<string, string | undefined>;
  homeDir?: string;
  platform?: NodeJS.Platform;
  /** Disable standard host directories (e.g. `/opt/homebrew/bin`) when testing missing-rclone behavior. */
  searchOnlyEnvPath?: boolean;
}

/**
 * Resolves the `rclone` binary across explicit override, `HUMA_RCLONE_BIN`, and enriched PATH
 * (`/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin`, etc.). Returns `null` if unavailable.
 */
export function findRcloneBinary(options?: FindRcloneBinaryOptions): string | null {
  const env = options?.env ?? process.env;
  const platform = options?.platform ?? process.platform;
  const rawOverride =
    options?.explicitBin !== undefined
      ? options.explicitBin.trim()
      : env.HUMA_RCLONE_BIN?.trim();

  if (options?.explicitBin !== undefined && rawOverride === "") {
    return null;
  }

  const candidateName = rawOverride && rawOverride.length > 0 ? rawOverride : "rclone";
  if (candidateName.includes("/") || candidateName.includes("\\")) {
    const abs = resolve(candidateName);
    return isExecutableFile(abs, platform) ? abs : null;
  }

  const searchDirs = options?.searchOnlyEnvPath
    ? (env.PATH ?? env.Path ?? "")
        .split(delimiter)
        .map((d) => d.trim())
        .filter(Boolean)
    : buildEnrichedPathDirs(env, options?.homeDir, platform);

  const exts = platform === "win32" ? [".exe", ".cmd", ".bat", ""] : [""];
  for (const dir of searchDirs) {
    for (const ext of exts) {
      const candidate = join(dir, `${candidateName}${ext}`);
      if (isExecutableFile(candidate, platform)) {
        return candidate;
      }
    }
  }

  return null;
}

export interface RcloneExecOptions {
  allowFailure?: boolean;
  cwd?: string;
  env?: Record<string, string | undefined>;
  timeoutMs?: number;
}

export class RcloneRunner {
  readonly bin: string;
  private readonly workDir?: string;
  private readonly humaHome?: string;

  constructor(bin?: string, options?: { workDir?: string; humaHome?: string }) {
    const explicit = bin?.trim() || process.env.HUMA_RCLONE_BIN?.trim();
    this.bin = explicit || findRcloneBinary() || "rclone";
    this.workDir = options?.workDir;
    this.humaHome = options?.humaHome;
  }

  resolveWorkDir(overrideCwd?: string): string {
    if (overrideCwd && isWritableNonRootDir(overrideCwd)) {
      return resolve(overrideCwd);
    }
    if (this.workDir && isWritableNonRootDir(this.workDir)) {
      return resolve(this.workDir);
    }
    return resolveRcloneWorkDir(this.humaHome);
  }

  async exec(args: string[], options?: RcloneExecOptions): Promise<RcloneExecResult> {
    const cwd = this.resolveWorkDir(options?.cwd);
    const env = buildRcloneEnv(options?.env ?? process.env);

    let proc: ReturnType<typeof Bun.spawn>;
    try {
      proc = Bun.spawn([this.bin, ...args], {
        cwd,
        env,
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      });
    } catch (err: unknown) {
      const msg = stripAnsi(err instanceof Error ? err.message : String(err));
      throw new Error(
        `Failed to execute rclone binary "${this.bin}": ${msg}. Install rclone (e.g. "brew install rclone") or use native webdav:// / s3:// / r2:// / gdrive:// remotes instead.`,
      );
    }

    let timeoutTimer: ReturnType<typeof setTimeout> | null = null;
    let timedOut = false;
    if (typeof options?.timeoutMs === "number" && options.timeoutMs > 0) {
      timeoutTimer = setTimeout(() => {
        timedOut = true;
        try {
          proc.kill();
        } catch {
          // ignore
        }
      }, options.timeoutMs);
    }

    let rawStdout: string;
    let rawStderr: string;
    let exitCode: number;
    try {
      [rawStdout, rawStderr, exitCode] = await Promise.all([
        new Response(proc.stdout as ReadableStream).text(),
        new Response(proc.stderr as ReadableStream).text(),
        proc.exited,
      ]);
    } finally {
      if (timeoutTimer) {
        clearTimeout(timeoutTimer);
      }
    }

    const stdout = stripAnsi(rawStdout);
    const stderr = stripAnsi(rawStderr);

    if (timedOut) {
      throw new Error(
        `rclone ${args.join(" ")} timed out after ${Math.round((options?.timeoutMs ?? 0) / 1000)}s.`,
      );
    }

    if (exitCode !== 0 && !options?.allowFailure) {
      const detail = stripAnsi(stderr.trim() || stdout.trim());
      throw new Error(`rclone ${args.join(" ")} failed (exit ${exitCode}): ${detail}`);
    }

    return { exitCode, stdout, stderr };
  }

  remoteTarget(remoteName: string, remotePath: string, subPath?: string): string {
    const joined = [remotePath, subPath]
      .filter((p): p is string => Boolean(p && p.length > 0))
      .map((p) => p.replace(/^\/+|\/+$/g, ""))
      .filter(Boolean)
      .join("/");
    return `${remoteName}:${joined}`;
  }

  async copyFileUp(localFile: string, remoteFile: string): Promise<void> {
    await this.exec(["copyto", localFile, remoteFile]);
  }

  async copyFileDown(remoteFile: string, localFile: string): Promise<boolean> {
    const res = await this.exec(["copyto", remoteFile, localFile], { allowFailure: true });
    return res.exitCode === 0 && existsSync(localFile);
  }

  async exists(remoteFile: string): Promise<boolean> {
    const res = await this.exec(["lsjson", "--stat", remoteFile], { allowFailure: true });
    if (res.exitCode === 0) {
      return true;
    }
    const fallback = await this.exec(["lsf", remoteFile], { allowFailure: true });
    return fallback.exitCode === 0 && fallback.stdout.trim().length > 0;
  }

  async deleteFile(remoteFile: string): Promise<void> {
    await this.exec(["deletefile", remoteFile], { allowFailure: true });
  }
}

export class RcloneObjectStore implements RemoteObjectStore {
  readonly transportKind = "rclone" as const;
  readonly supportsConditionalWrite = false;

  readonly rcloneRemoteName: string;
  readonly rcloneRemotePath: string;
  readonly url: string;
  private readonly runner: RcloneRunner;

  constructor(
    rcloneRemoteName: string,
    rcloneRemotePath: string,
    url: string,
    rcloneBin?: string,
    options?: { workDir?: string; humaHome?: string },
  ) {
    this.rcloneRemoteName = rcloneRemoteName;
    this.rcloneRemotePath = rcloneRemotePath;
    this.url = url;
    this.runner = new RcloneRunner(rcloneBin, options);
  }

  private target(key: string): string {
    return this.runner.remoteTarget(this.rcloneRemoteName, this.rcloneRemotePath, key);
  }

  async verify(): Promise<{ ok: boolean; message?: string }> {
    try {
      const ver = await this.runner.exec(["version"], { allowFailure: true });
      if (ver.exitCode !== 0) {
        return { ok: false, message: ver.stderr.trim() || "rclone binary not available." };
      }

      const remotesRes = await this.runner.exec(["listremotes"], { allowFailure: true });
      if (remotesRes.exitCode !== 0) {
        return { ok: false, message: remotesRes.stderr.trim() || "rclone listremotes failed." };
      }

      const configured = remotesRes.stdout
        .split(/\r?\n/)
        .map((line) => line.trim().replace(/:$/, ""))
        .filter(Boolean);

      if (!configured.includes(this.rcloneRemoteName)) {
        return {
          ok: false,
          message: `rclone remote "${this.rcloneRemoteName}" is not configured (available: ${configured.join(", ") || "none"}). Run "rclone config".`,
        };
      }

      return {
        ok: true,
        message: `rclone remote "${this.rcloneRemoteName}:" verified (${this.url}).`,
      };
    } catch (err: unknown) {
      return {
        ok: false,
        message: err instanceof Error ? err.message : String(err),
      };
    }
  }

  async read(key: string): Promise<ObjectReadResult | null> {
    const tmpDir = mkdtempSync(join(tmpdir(), "huma-rclone-get-"));
    try {
      const dst = join(tmpDir, "obj");
      const ok = await this.runner.copyFileDown(this.target(key), dst);
      if (!ok) {
        return null;
      }
      return { bytes: new Uint8Array(readFileSync(dst)) };
    } finally {
      rmSync(tmpDir, { recursive: true, force: true });
    }
  }

  async write(
    key: string,
    bytes: Uint8Array,
    _options?: ObjectWriteOptions,
  ): Promise<{ etag?: string }> {
    const tmpDir = mkdtempSync(join(tmpdir(), "huma-rclone-put-"));
    try {
      const src = join(tmpDir, "obj");
      writeFileSync(src, bytes);
      await this.runner.copyFileUp(src, this.target(key));
      return {};
    } finally {
      rmSync(tmpDir, { recursive: true, force: true });
    }
  }

  async exists(key: string): Promise<boolean> {
    return this.runner.exists(this.target(key));
  }

  async delete(key: string): Promise<void> {
    await this.runner.deleteFile(this.target(key));
  }
}

export class RcloneStorageTransport extends ObjectBundleTransport {
  readonly rcloneRemoteName: string;
  readonly rcloneRemotePath: string;

  constructor(
    repo: HumaRepository,
    remoteName: string,
    url: string,
    options?: RcloneTransportOptions,
  ) {
    const parsed = parseRemoteUrl(url);
    if (parsed.kind !== "rclone") {
      throw new Error(`Expected rclone:// URL for RcloneStorageTransport, got "${url}".`);
    }

    const store = new RcloneObjectStore(
      parsed.remoteName,
      parsed.remotePath,
      parsed.sanitizedUrl,
      options?.rcloneBin,
      {
        workDir: options?.rcloneWorkDir,
        humaHome: repo.paths.home,
      },
    );
    super(repo, remoteName, parsed.sanitizedUrl, store, options);
    this.rcloneRemoteName = parsed.remoteName;
    this.rcloneRemotePath = parsed.remotePath;
  }
}
