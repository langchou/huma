import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import {
  type BlobPointer,
  BlobPointerSchema,
  getBlobCacheAbsPath,
  type SgitRepository,
} from "@sgit/core";
import type { BlobStore } from "./types.ts";

export interface ReferencedBlob {
  pointer: BlobPointer;
  repoRelPath: string;
}

export async function collectBlobPointersAtRef(
  repo: SgitRepository,
  ref: string,
): Promise<ReferencedBlob[]> {
  const treeFiles = await repo.git.listTreeFiles(ref, "projects");
  const pointers: ReferencedBlob[] = [];
  const seenSha = new Set<string>();

  for (const file of treeFiles) {
    if (!file.endsWith(".sgit-blob.json")) {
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
  repo: SgitRepository,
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
  repo: SgitRepository,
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
    mkdirSync(dirname(localAbs), { recursive: true });
    writeFileSync(localAbs, bytes);
    downloaded += 1;
  }

  return { downloaded, missingRemote };
}

/**
 * Filesystem-backed content-addressed BlobStore used for local/NAS bare Git remotes.
 */
export class LocalDirectoryBlobStore implements BlobStore {
  readonly rootDir: string;

  constructor(rootDir: string) {
    this.rootDir = rootDir;
  }

  private blobPath(sha256: string): string {
    return join(this.rootDir, "sha256", sha256.slice(0, 2), sha256);
  }

  async has(sha256: string): Promise<boolean> {
    return existsSync(this.blobPath(sha256));
  }

  async put(sha256: string, content: Uint8Array): Promise<void> {
    const target = this.blobPath(sha256);
    mkdirSync(dirname(target), { recursive: true });
    writeFileSync(target, content);
  }

  async get(sha256: string): Promise<Uint8Array | null> {
    const target = this.blobPath(sha256);
    if (!existsSync(target)) {
      return null;
    }
    return new Uint8Array(readFileSync(target));
  }

  async delete(sha256: string): Promise<void> {
    const target = this.blobPath(sha256);
    if (existsSync(target)) {
      rmSync(target, { force: true });
    }
  }
}
