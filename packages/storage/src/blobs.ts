import { existsSync, rmSync } from "node:fs";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import {
  type BlobPointer,
  BlobPointerSchema,
  getBlobCacheAbsPath,
  type HumaRepository,
  sha256Hex,
} from "@huma/core";
import {
  CiphertextIntegrityError,
  decodeStorageObjectAsync,
  encodeStorageObjectAsync,
  type EncryptionSecretInput,
} from "./crypto-codec.ts";
import type { BlobStore } from "./types.ts";

export const DEFAULT_SYNC_CONCURRENCY = 6;

export function resolveSyncConcurrency(explicit?: number): number {
  if (typeof explicit === "number" && Number.isFinite(explicit) && explicit >= 1) {
    return Math.floor(explicit);
  }
  const envRaw = Number(process.env.HUMA_SYNC_CONCURRENCY);
  if (Number.isFinite(envRaw) && envRaw >= 1) {
    return Math.floor(envRaw);
  }
  return DEFAULT_SYNC_CONCURRENCY;
}

export interface RunWithConcurrencyOptions {
  /** Optional gentle sleep (ms) between items per worker for low-impact background transfers (default: 0). */
  pacingDelayMs?: number;
}

/**
 * Runs an async worker over `items` with bounded concurrency, preserving output order
 * and stopping new dispatches on the first error.
 */
export async function runWithConcurrency<T, R>(
  items: readonly T[],
  concurrency: number,
  fn: (item: T, index: number) => Promise<R>,
  options?: RunWithConcurrencyOptions,
): Promise<R[]> {
  if (items.length === 0) {
    return [];
  }
  const limit = Math.max(1, Math.min(Math.floor(concurrency) || 1, items.length));
  const pacingDelayMs =
    typeof options?.pacingDelayMs === "number" &&
    Number.isFinite(options.pacingDelayMs) &&
    options.pacingDelayMs > 0
      ? Math.floor(options.pacingDelayMs)
      : 0;
  const results = new Array<R>(items.length);
  let nextIndex = 0;
  let aborted = false;

  const workers = Array.from({ length: limit }, async () => {
    while (!aborted) {
      const current = nextIndex;
      if (current >= items.length) {
        return;
      }
      nextIndex += 1;
      try {
        results[current] = await fn(items[current]!, current);
      } catch (err) {
        aborted = true;
        throw err;
      }
      if (pacingDelayMs > 0 && !aborted && nextIndex < items.length) {
        await Bun.sleep(pacingDelayMs);
      }
    }
  });

  await Promise.all(workers);
  return results;
}

export interface ReferencedBlob {
  pointer: BlobPointer;
  repoRelPath: string;
}

export interface SyncBlobsOptions {
  concurrency?: number;
  /** Optional gentle pacing sleep (ms) between blob transfers (default: 0). */
  pacingDelayMs?: number;
}

export interface UploadedBlobRecord {
  sha256: string;
  sizeBytes: number;
  wireBytes: number;
  uploadedAt: string;
}

export interface ConfirmedBlobRecord {
  sha256: string;
  sizeBytes: number;
}

export interface SyncBlobsUpResult {
  uploaded: number;
  blobsSkippedExisting: number;
  rawBytesUploaded: number;
  wireBytesUploaded: number;
  durationMs: number;
  uploadedBlobs: UploadedBlobRecord[];
  confirmedExistingBlobs: ConfirmedBlobRecord[];
  missingLocal: string[];
}

export interface SyncBlobsDownResult {
  downloaded: number;
  skippedLocal: number;
  durationMs: number;
  missingRemote: string[];
}

export async function collectBlobPointersAtRef(
  repo: HumaRepository,
  ref: string,
  options?: SyncBlobsOptions,
): Promise<ReferencedBlob[]> {
  const treeFiles = await repo.git.listTreeFiles(ref, "projects");
  const blobFiles = treeFiles.filter((file) => file.endsWith(".huma-blob.json"));
  if (blobFiles.length === 0) {
    return [];
  }

  const concurrency = resolveSyncConcurrency(options?.concurrency);
  const parsedEntries = await runWithConcurrency(
    blobFiles,
    concurrency,
    async (file): Promise<ReferencedBlob | null> => {
      const raw = await repo.git.showFileText(ref, file);
      if (!raw) return null;
      try {
        const pointer = BlobPointerSchema.parse(JSON.parse(raw));
        return { pointer, repoRelPath: file };
      } catch {
        // ignore malformed blob pointer files
        return null;
      }
    },
  );

  const pointers: ReferencedBlob[] = [];
  const seenSha = new Set<string>();
  for (const entry of parsedEntries) {
    if (!entry) continue;
    if (!seenSha.has(entry.pointer.sha256)) {
      seenSha.add(entry.pointer.sha256);
      pointers.push(entry);
    }
  }

  return pointers;
}

export async function syncBlobsUp(
  repo: HumaRepository,
  ref: string,
  blobStore: BlobStore,
  options?: SyncBlobsOptions,
): Promise<SyncBlobsUpResult> {
  const startedAt = Date.now();
  const concurrency = resolveSyncConcurrency(options?.concurrency);
  const refs = await collectBlobPointersAtRef(repo, ref, { concurrency });

  let uploaded = 0;
  let blobsSkippedExisting = 0;
  let rawBytesUploaded = 0;
  let wireBytesUploaded = 0;
  const uploadedBlobs: UploadedBlobRecord[] = [];
  const confirmedExistingBlobs: ConfirmedBlobRecord[] = [];
  const missingLocal: string[] = [];

  await runWithConcurrency(
    refs,
    concurrency,
    async ({ pointer }) => {
      const existsRemote = await blobStore.has(pointer.sha256);
      if (existsRemote) {
        blobsSkippedExisting += 1;
        confirmedExistingBlobs.push({
          sha256: pointer.sha256,
          sizeBytes: pointer.sizeBytes,
        });
        return;
      }

      const localAbs = getBlobCacheAbsPath(repo.paths, pointer.sha256);
      if (!existsSync(localAbs)) {
        missingLocal.push(pointer.sha256);
        return;
      }

      const bytes = new Uint8Array(await readFile(localAbs));
      let wireBytes = bytes.byteLength;
      if (blobStore.putWithMetrics) {
        const metrics = await blobStore.putWithMetrics(pointer.sha256, bytes);
        wireBytes = metrics.wireBytes;
      } else {
        await blobStore.put(pointer.sha256, bytes);
      }

      uploaded += 1;
      rawBytesUploaded += bytes.byteLength;
      wireBytesUploaded += wireBytes;
      uploadedBlobs.push({
        sha256: pointer.sha256,
        sizeBytes: bytes.byteLength,
        wireBytes,
        uploadedAt: new Date().toISOString(),
      });
    },
    { pacingDelayMs: options?.pacingDelayMs },
  );

  return {
    uploaded,
    blobsSkippedExisting,
    rawBytesUploaded,
    wireBytesUploaded,
    durationMs: Date.now() - startedAt,
    uploadedBlobs,
    confirmedExistingBlobs,
    missingLocal,
  };
}

export async function syncBlobsDownForRefs(
  repo: HumaRepository,
  refs: readonly string[],
  blobStore: BlobStore,
  options?: SyncBlobsOptions,
): Promise<SyncBlobsDownResult> {
  const startedAt = Date.now();
  const concurrency = resolveSyncConcurrency(options?.concurrency);
  const uniqueRefs = Array.from(new Set(refs.filter((r) => r && r.trim().length > 0)));
  if (uniqueRefs.length === 0) {
    return {
      downloaded: 0,
      skippedLocal: 0,
      durationMs: 0,
      missingRemote: [],
    };
  }

  const dedupedPointers: ReferencedBlob[] = [];
  const seenSha = new Set<string>();
  for (const ref of uniqueRefs) {
    const refPointers = await collectBlobPointersAtRef(repo, ref, { concurrency });
    for (const entry of refPointers) {
      if (!seenSha.has(entry.pointer.sha256)) {
        seenSha.add(entry.pointer.sha256);
        dedupedPointers.push(entry);
      }
    }
  }

  let downloaded = 0;
  let skippedLocal = 0;
  const missingRemote: string[] = [];

  await runWithConcurrency(
    dedupedPointers,
    concurrency,
    async ({ pointer }) => {
      const localAbs = getBlobCacheAbsPath(repo.paths, pointer.sha256);
      if (existsSync(localAbs)) {
        skippedLocal += 1;
        return;
      }
      const bytes = await blobStore.get(pointer.sha256);
      if (!bytes) {
        missingRemote.push(pointer.sha256);
        return;
      }
      const actualSha = sha256Hex(bytes);
      if (actualSha !== pointer.sha256) {
        throw new CiphertextIntegrityError(
          `Downloaded blob "${pointer.sha256}" failed SHA-256 integrity verification (got "${actualSha}").`,
        );
      }
      await mkdir(dirname(localAbs), { recursive: true });
      await writeFile(localAbs, bytes);
      downloaded += 1;
    },
    { pacingDelayMs: options?.pacingDelayMs },
  );

  return {
    downloaded,
    skippedLocal,
    durationMs: Date.now() - startedAt,
    missingRemote,
  };
}

export async function syncBlobsDown(
  repo: HumaRepository,
  ref: string,
  blobStore: BlobStore,
  options?: SyncBlobsOptions,
): Promise<SyncBlobsDownResult> {
  return syncBlobsDownForRefs(repo, [ref], blobStore, options);
}

export interface LocalDirectoryBlobStoreOptions {
  compress?: boolean;
  secret?: EncryptionSecretInput | null;
  resolveSecret?: () => EncryptionSecretInput | null | undefined;
}

/**
 * Filesystem-backed content-addressed BlobStore used for local/NAS bare Git remotes.
 */
export class LocalDirectoryBlobStore implements BlobStore {
  readonly rootDir: string;
  private readonly compress: boolean;
  private readonly secret?: EncryptionSecretInput | null;
  private readonly resolveSecret?: () => EncryptionSecretInput | null | undefined;

  constructor(rootDir: string, options?: LocalDirectoryBlobStoreOptions) {
    this.rootDir = rootDir;
    this.compress = options?.compress !== false;
    this.secret = options?.secret;
    this.resolveSecret = options?.resolveSecret;
  }

  private activeSecret(): EncryptionSecretInput | null {
    return this.resolveSecret?.() ?? this.secret ?? null;
  }

  private blobPath(sha256: string): string {
    return join(this.rootDir, "sha256", sha256.slice(0, 2), sha256);
  }

  async has(sha256: string): Promise<boolean> {
    return existsSync(this.blobPath(sha256));
  }

  async putWithMetrics(
    sha256: string,
    content: Uint8Array,
  ): Promise<{ rawBytes: number; wireBytes: number }> {
    const target = this.blobPath(sha256);
    const encoded = await encodeStorageObjectAsync(content, {
      compress: this.compress,
      secret: this.activeSecret(),
    });
    await mkdir(dirname(target), { recursive: true });
    await writeFile(target, encoded);
    return { rawBytes: content.byteLength, wireBytes: encoded.byteLength };
  }

  async put(sha256: string, content: Uint8Array): Promise<void> {
    await this.putWithMetrics(sha256, content);
  }

  async get(sha256: string): Promise<Uint8Array | null> {
    const target = this.blobPath(sha256);
    if (!existsSync(target)) {
      return null;
    }
    const raw = new Uint8Array(await readFile(target));
    return decodeStorageObjectAsync(raw, {
      secret: this.activeSecret(),
    });
  }

  async delete(sha256: string): Promise<void> {
    const target = this.blobPath(sha256);
    if (existsSync(target)) {
      rmSync(target, { force: true });
    }
  }
}
