import { existsSync } from "node:fs";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, posix } from "node:path";
import type { HumaRepository } from "@huma/core";
import { ObjectBundleTransport, type ObjectBundleTransportOptions } from "./object-bundle-transport.ts";
import {
  type ObjectReadResult,
  type ObjectWriteOptions,
  parseRemoteUrl,
  type RemoteObjectStore,
} from "./types.ts";

export interface CfR2TransportOptions extends ObjectBundleTransportOptions {
  /** Override the Wrangler CLI invocation (e.g. for tests or custom binary). */
  wranglerCommand?: string[];
  /** Optional client-side AES-256-GCM encryption passphrase (inherited from ObjectBundleTransportOptions). */
  passphrase?: string;
}

interface ExecResult {
  exitCode: number;
  stdout: string;
  stderr: string;
}

export function resolveWranglerCommand(explicit?: string[]): string[] {
  if (explicit && explicit.length > 0) {
    return explicit;
  }
  const envBin = process.env.HUMA_WRANGLER_BIN?.trim();
  if (envBin) {
    return [envBin];
  }
  if (Bun.which("wrangler")) {
    return ["wrangler"];
  }
  if (Bun.which("bunx")) {
    return ["bunx", "wrangler"];
  }
  if (Bun.which("npx")) {
    return ["npx", "--yes", "wrangler"];
  }
  throw new Error(
    "Cloudflare Wrangler CLI not found. Install it with `bun add -g wrangler` or `npm install -g wrangler`, then run `huma mount cloudflare`.",
  );
}

async function execWrangler(cmd: string[], args: string[]): Promise<ExecResult> {
  const proc = Bun.spawn([...cmd, ...args], {
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

function isNotFoundOutput(stdout: string, stderr: string): boolean {
  const combined = `${stdout}\n${stderr}`;
  return /does not exist|not found|no such key|nosuchkey|\b404\b|\b10007\b/i.test(combined);
}

function isAuthErrorOutput(stdout: string, stderr: string): boolean {
  const combined = `${stdout}\n${stderr}`;
  return /not authenticated|not logged in|please run.*login|authentication error|unauthorized|\b401\b|\b403\b/i.test(
    combined,
  );
}

/**
 * Zero-server Cloudflare R2 object store powered by Cloudflare's browser OAuth session
 * via the official Wrangler CLI (`wrangler r2 object get/put/delete --remote`).
 * No S3 Access Keys, no Secret Keys, no Worker deployment required.
 */
export class CfR2ObjectStore implements RemoteObjectStore {
  readonly transportKind = "cf-r2" as const;
  readonly supportsConditionalWrite = false;
  readonly bucket: string;
  readonly prefix: string;
  private readonly wranglerCommand?: string[];

  constructor(bucket: string, prefix = "", options?: { wranglerCommand?: string[] }) {
    this.bucket = bucket;
    this.prefix = prefix.replace(/^\/+|\/+$/g, "");
    this.wranglerCommand = options?.wranglerCommand;
  }

  private getCmd(): string[] {
    return resolveWranglerCommand(this.wranglerCommand);
  }

  private objectSpec(key: string): string {
    const cleanKey = key.replace(/^\/+/, "");
    const fullKey = this.prefix ? posix.join(this.prefix, cleanKey) : cleanKey;
    return `${this.bucket}/${fullKey}`;
  }

  async verify(): Promise<{ ok: boolean; message?: string }> {
    let cmd: string[];
    try {
      cmd = this.getCmd();
    } catch (err) {
      return { ok: false, message: err instanceof Error ? err.message : String(err) };
    }

    const who = await execWrangler(cmd, ["whoami"]);
    if (who.exitCode !== 0 || isAuthErrorOutput(who.stdout, who.stderr)) {
      return {
        ok: false,
        message: 'Not signed in to Cloudflare. Run "huma mount cloudflare" to sign in via browser OAuth.',
      };
    }

    const list = await execWrangler(cmd, ["r2", "bucket", "list"]);
    if (list.exitCode !== 0) {
      return {
        ok: false,
        message: `Failed to verify Cloudflare R2 bucket "${this.bucket}": ${(list.stderr || list.stdout).trim()}`,
      };
    }

    const combined = `${list.stdout}\n${list.stderr}`;
    if (!combined.includes(this.bucket)) {
      return {
        ok: false,
        message: `Cloudflare R2 bucket "${this.bucket}" not found. Run "huma mount cloudflare --bucket ${this.bucket}" to create and mount it.`,
      };
    }

    return {
      ok: true,
      message: `Cloudflare R2 (OAuth) bucket "${this.bucket}"${this.prefix ? `/${this.prefix}` : ""} is reachable.`,
    };
  }

  async read(key: string): Promise<ObjectReadResult | null> {
    const cmd = this.getCmd();
    const tmpDir = await mkdtemp(join(tmpdir(), "huma-cfr2-get-"));
    const outFile = join(tmpDir, "object.bin");
    try {
      const res = await execWrangler(cmd, [
        "r2",
        "object",
        "get",
        this.objectSpec(key),
        "--file",
        outFile,
        "--remote",
      ]);

      if (res.exitCode !== 0) {
        if (isNotFoundOutput(res.stdout, res.stderr)) {
          return null;
        }
        if (isAuthErrorOutput(res.stdout, res.stderr)) {
          throw new Error(
            `Cloudflare OAuth session expired while reading "${key}". Run "huma mount cloudflare --relogin".`,
          );
        }
        throw new Error(
          `Cloudflare R2 GET "${this.objectSpec(key)}" failed: ${(res.stderr || res.stdout).trim()}`,
        );
      }

      if (!existsSync(outFile)) {
        return null;
      }
      return { bytes: new Uint8Array(await readFile(outFile)) };
    } finally {
      await rm(tmpDir, { recursive: true, force: true });
    }
  }

  async write(
    key: string,
    bytes: Uint8Array,
    options?: ObjectWriteOptions,
  ): Promise<{ etag?: string }> {
    const cmd = this.getCmd();
    const tmpDir = await mkdtemp(join(tmpdir(), "huma-cfr2-put-"));
    const inFile = join(tmpDir, "object.bin");
    try {
      await writeFile(inFile, bytes);
      const args = [
        "r2",
        "object",
        "put",
        this.objectSpec(key),
        "--file",
        inFile,
        "--remote",
      ];
      if (options?.contentType) {
        args.push("--content-type", options.contentType);
      }

      const res = await execWrangler(cmd, args);
      if (res.exitCode !== 0) {
        if (isAuthErrorOutput(res.stdout, res.stderr)) {
          throw new Error(
            `Cloudflare OAuth session expired while writing "${key}". Run "huma mount cloudflare --relogin".`,
          );
        }
        throw new Error(
          `Cloudflare R2 PUT "${this.objectSpec(key)}" failed: ${(res.stderr || res.stdout).trim()}`,
        );
      }
      return {};
    } finally {
      await rm(tmpDir, { recursive: true, force: true });
    }
  }

  /**
   * Checks remote object existence. Because Wrangler CLI does not expose an R2 HEAD command,
   * this falls back to GET; `ObjectBundleTransport` avoids calling `exists()` for already-indexed
   * blobs by seeding `ObjectBlobStore.knownPresent` from `manifest.json` (`manifest.blobs`).
   */
  async exists(key: string): Promise<boolean> {
    const result = await this.read(key);
    return result !== null;
  }

  async delete(key: string): Promise<void> {
    const cmd = this.getCmd();
    const res = await execWrangler(cmd, [
      "r2",
      "object",
      "delete",
      this.objectSpec(key),
      "--remote",
    ]);
    if (res.exitCode !== 0 && !isNotFoundOutput(res.stdout, res.stderr)) {
      throw new Error(
        `Cloudflare R2 DELETE "${this.objectSpec(key)}" failed: ${(res.stderr || res.stdout).trim()}`,
      );
    }
  }
}

export class CfR2StorageTransport extends ObjectBundleTransport {
  constructor(
    repo: HumaRepository,
    remoteName: string,
    url: string,
    options?: CfR2TransportOptions,
  ) {
    const parsed = parseRemoteUrl(url);
    if (parsed.kind !== "cf-r2") {
      throw new Error(`Expected cf-r2:// URL, got "${url}".`);
    }
    const store = new CfR2ObjectStore(parsed.bucket, parsed.prefix, {
      wranglerCommand: options?.wranglerCommand,
    });
    super(repo, remoteName, parsed.sanitizedUrl, store, options);
  }
}
