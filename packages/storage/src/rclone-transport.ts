import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { HumaRepository } from "@huma/core";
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
  /** Optional client-side AES-256-GCM encryption passphrase (inherited from ObjectBundleTransportOptions). */
  passphrase?: string;
}

export class RcloneRunner {
  readonly bin: string;

  constructor(bin?: string) {
    this.bin = bin ?? process.env.HUMA_RCLONE_BIN ?? "rclone";
  }

  async exec(args: string[], options?: { allowFailure?: boolean }): Promise<RcloneExecResult> {
    let proc: ReturnType<typeof Bun.spawn>;
    try {
      proc = Bun.spawn([this.bin, ...args], {
        stdout: "pipe",
        stderr: "pipe",
      });
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : String(err);
      throw new Error(
        `Failed to execute rclone binary "${this.bin}": ${msg}. Install rclone (e.g. "brew install rclone") or use native webdav:// / s3:// / r2:// remotes instead.`,
      );
    }

    const [stdout, stderr, exitCode] = await Promise.all([
      new Response(proc.stdout as ReadableStream).text(),
      new Response(proc.stderr as ReadableStream).text(),
      proc.exited,
    ]);

    if (exitCode !== 0 && !options?.allowFailure) {
      throw new Error(
        `rclone ${args.join(" ")} failed (exit ${exitCode}): ${stderr.trim() || stdout.trim()}`,
      );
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

  constructor(rcloneRemoteName: string, rcloneRemotePath: string, url: string, rcloneBin?: string) {
    this.rcloneRemoteName = rcloneRemoteName;
    this.rcloneRemotePath = rcloneRemotePath;
    this.url = url;
    this.runner = new RcloneRunner(rcloneBin);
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
    );
    super(repo, remoteName, parsed.sanitizedUrl, store, options);
    this.rcloneRemoteName = parsed.remoteName;
    this.rcloneRemotePath = parsed.remotePath;
  }
}
