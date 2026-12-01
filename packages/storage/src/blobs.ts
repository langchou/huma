import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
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
  decodeStoragePayload,
  encodeStoragePayload,
  type EncryptionSecretInput,
} from "./crypto-codec.ts";
import type { BlobStore } from "./types.ts";

export interface ReferencedBlob {
  pointer: BlobPointer;
  repoRelPath: string;
}

export async function collectBlobPointersAtRef(
  repo: HumaRepository,
  ref: string,
): Promise<ReferencedBlob[]> {
  const treeFiles = await repo.git.listTreeFiles(ref, "projects");
  const pointers: ReferencedBlob[] = [];
  const seenSha = new Set<string>();

  for (const file of treeFiles) {
    if (!file.endsWith(".huma-blob.json")) {
      continue;
    }
    const raw = await repo.git.showFileText(ref, file);
    if (!raw) continue;
    try {
      const pointer = BlobPointerSchema.parse(JSON.parse(raw));
      if (!seenSha.has(pointer.sha256)) {
        seenSha.add(pointer.sha256);
        pointers.push({ pointer, repoRelPath: file });
      }
    } catch {
      // ignore malformed blob pointer files
    }
  }

  return pointers;
}

export async function syncBlobsUp(
  repo: HumaRepository,
  ref: string,
  blobStore: BlobStore,
): Promise<{ uploaded: number; missingLocal: string[] }> {
  const refs = await collectBlobPointersAtRef(repo, ref);
  let uploaded = 0;
  const missingLocal: string[] = [];

  for (const { pointer } of refs) {
    const existsRemote = await blobStore.has(pointer.sha256);
    if (existsRemote) {
      continue;
    }
    const localAbs = getBlobCacheAbsPath(repo.paths, pointer.sha256);
    if (!existsSync(localAbs)) {
      missingLocal.push(pointer.sha256);
      continue;
    }
    const bytes = new Uint8Array(readFileSync(localAbs));
    await blobStore.put(pointer.sha256, bytes);
    uploaded += 1;
  }

  return { uploaded, missingLocal };
}

export async function syncBlobsDown(
  repo: HumaRepository,
  ref: string,
  blobStore: BlobStore,
): Promise<{ downloaded: number; missingRemote: string[] }> {
  const refs = await collectBlobPointersAtRef(repo, ref);
  let downloaded = 0;
  const missingRemote: string[] = [];

  for (const { pointer } of refs) {
    const localAbs = getBlobCacheAbsPath(repo.paths, pointer.sha256);
    if (existsSync(localAbs)) {
      continue;
    }
    const bytes = await blobStore.get(pointer.sha256);
    if (!bytes) {
      missingRemote.push(pointer.sha256);
      continue;
    }
    const actualSha = sha256Hex(bytes);
    if (actualSha !== pointer.sha256) {
      throw new CiphertextIntegrityError(
        `Downloaded blob "${pointer.sha256}" failed SHA-256 integrity verification (got "${actualSha}").`,
      );
    }
    mkdirSync(dirname(localAbs), { recursive: true });
    writeFileSync(localAbs, bytes);
    downloaded += 1;
  }

  return { downloaded, missingRemote };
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

  async put(sha256: string, content: Uint8Array): Promise<void> {
    const target = this.blobPath(sha256);
    const encoded = encodeStoragePayload(content, {
      compress: this.compress,
      secret: this.activeSecret(),
    });
    mkdirSync(dirname(target), { recursive: true });
    writeFileSync(target, encoded);
  }

  async get(sha256: string): Promise<Uint8Array | null> {
    const target = this.blobPath(sha256);
    if (!existsSync(target)) {
      return null;
    }
    const raw = new Uint8Array(readFileSync(target));
    return decodeStoragePayload(raw, {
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
