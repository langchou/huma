import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join, posix } from "node:path";
import { z } from "zod";
import { type HumaRepository, shortHash } from "@huma/core";
import { adoptRemoteBranchTip, canSafelyAdoptRemoteHistory } from "./adopt.ts";
import { syncBlobsDown, syncBlobsUp } from "./blobs.ts";
import {
  type BlobStore,
  OptimisticLockConflictError,
  PreconditionFailedError,
  type RemoteObjectStore,
  type StorageSyncOptions,
  type StorageSyncResult,
  type StorageTransport,
} from "./types.ts";

export const BundleManifestRefSchema = z.object({
  commitSha: z.string().regex(/^[a-f0-9]{40}$/),
  bundleKey: z.string().min(1),
  updatedAt: z.string().datetime(),
  deviceId: z.string().min(1),
});
export type BundleManifestRef = z.infer<typeof BundleManifestRefSchema>;

export const BundleManifestEntrySchema = z.object({
  key: z.string().min(1),
  baseSha: z.string().regex(/^[a-f0-9]{40}$/).nullable(),
  headSha: z.string().regex(/^[a-f0-9]{40}$/),
  refs: z.array(z.string()),
  createdAt: z.string().datetime(),
  deviceId: z.string().min(1),
  sizeBytes: z.number().int().nonnegative(),
});
export type BundleManifestEntry = z.infer<typeof BundleManifestEntrySchema>;

export const BundleManifestSchema = z.object({
  schemaVersion: z.literal(1).default(1),
  generation: z.number().int().nonnegative(),
  updatedAt: z.string().datetime(),
  updatedBy: z.string().min(1),
  defaultBranch: z.string().min(1).default("main"),
  refs: z.record(z.string(), BundleManifestRefSchema).default({}),
  bundles: z.array(BundleManifestEntrySchema).default([]),
});
export type BundleManifest = z.infer<typeof BundleManifestSchema>;

const AdvisoryLockSchema = z.object({
  lockId: z.string().min(1),
  owner: z.string().min(1),
  acquiredAt: z.string().datetime(),
  expiresAt: z.string().datetime(),
});
type AdvisoryLock = z.infer<typeof AdvisoryLockSchema>;

export interface ObjectBundleTransportOptions {
  lockLeaseMs?: number;
  maxLockRetries?: number;
}

const MANIFEST_KEY = "manifest.json";
const LOCK_KEY = "locks/sync.lock.json";

export class ObjectBlobStore implements BlobStore {
  private readonly store: RemoteObjectStore;
  private readonly knownPresent = new Set<string>();

  constructor(store: RemoteObjectStore) {
    this.store = store;
  }

  private blobKey(sha256: string): string {
    return posix.join("blobs", "sha256", sha256.slice(0, 2), sha256);
  }

  async has(sha256: string): Promise<boolean> {
    if (this.knownPresent.has(sha256)) {
      return true;
    }
    const present = await this.store.exists(this.blobKey(sha256));
    if (present) {
      this.knownPresent.add(sha256);
    }
    return present;
  }

  async put(sha256: string, content: Uint8Array): Promise<void> {
    await this.store.write(this.blobKey(sha256), content, {
      contentType: "application/octet-stream",
    });
    this.knownPresent.add(sha256);
  }

  async get(sha256: string): Promise<Uint8Array | null> {
    const res = await this.store.read(this.blobKey(sha256));
    if (!res) {
      return null;
    }
    this.knownPresent.add(sha256);
    return res.bytes;
  }

  async delete(sha256: string): Promise<void> {
    await this.store.delete(this.blobKey(sha256));
    this.knownPresent.delete(sha256);
  }
}

/**
 * Generic Git-Bundle + Content-Addressed Blob transport backed by any `RemoteObjectStore`
 * (WebDAV, S3/R2, rclone, etc.), supporting both native HTTP ETag CAS and advisory lease CAS.
 */
export class ObjectBundleTransport implements StorageTransport {
  readonly kind: RemoteObjectStore["transportKind"];
  readonly remoteName: string;
  readonly url: string;
  readonly store: RemoteObjectStore;
  readonly blobStore: ObjectBlobStore;

  protected readonly repo: HumaRepository;
  protected readonly lockLeaseMs: number;
  protected readonly maxLockRetries: number;

  constructor(
    repo: HumaRepository,
    remoteName: string,
    url: string,
    store: RemoteObjectStore,
    options?: ObjectBundleTransportOptions,
  ) {
    this.repo = repo;
    this.remoteName = remoteName;
    this.url = url;
    this.store = store;
    this.kind = store.transportKind;
    this.blobStore = new ObjectBlobStore(store);
    this.lockLeaseMs = options?.lockLeaseMs ?? 30_000;
    this.maxLockRetries = options?.maxLockRetries ?? 3;
  }

  async verify(): Promise<{ ok: boolean; message?: string }> {
    return this.store.verify();
  }

  async readManifestWithEtag(): Promise<{ manifest: BundleManifest; etag?: string } | null> {
    const res = await this.store.read(MANIFEST_KEY);
    if (!res || res.bytes.byteLength === 0) {
      return null;
    }
    const text = new TextDecoder("utf-8").decode(res.bytes).trim();
    if (!text) {
      return null;
    }
    return {
      manifest: BundleManifestSchema.parse(JSON.parse(text)),
      etag: res.etag,
    };
  }

  async readManifest(): Promise<BundleManifest | null> {
    const res = await this.readManifestWithEtag();
    return res?.manifest ?? null;
  }

  async lsRemote(): Promise<Record<string, string>> {
    const manifest = await this.readManifest();
    if (!manifest) {
      return {};
    }
    const refs: Record<string, string> = {};
    for (const [refName, entry] of Object.entries(manifest.refs)) {
      refs[refName] = entry.commitSha;
    }
    return refs;
  }

  private async fetchManifestBundles(manifest: BundleManifest): Promise<void> {
    const cacheDir = join(this.repo.paths.bundlesCacheDir, this.remoteName);
    mkdirSync(cacheDir, { recursive: true });

    for (const bundle of manifest.bundles) {
      const localName = bundle.key.replace(/^bundles\//, "").replace(/\//g, "_");
      const localPath = join(cacheDir, localName);

      if (!existsSync(localPath)) {
        const res = await this.store.read(bundle.key);
        if (!res) {
          throw new Error(`Failed to download remote bundle "${bundle.key}" from ${this.url}.`);
        }
        writeFileSync(localPath, res.bytes);
      }

      const refspecs: string[] = [];
      for (const ref of bundle.refs) {
        if (ref.startsWith("refs/heads/")) {
          const branchName = ref.slice("refs/heads/".length);
          refspecs.push(`+${ref}:refs/remotes/${this.remoteName}/${branchName}`);
        } else if (ref.startsWith("refs/tags/checkpoint/")) {
          refspecs.push(`+${ref}:${ref}`);
        }
      }

      if (refspecs.length > 0) {
        await this.repo.git.exec(["fetch", localPath, ...refspecs], { allowFailure: true });
      }
    }

    for (const [refName, info] of Object.entries(manifest.refs)) {
      if (refName.startsWith("refs/heads/")) {
        const branchName = refName.slice("refs/heads/".length);
        const resolved = await this.repo.git.resolveRef(info.commitSha);
        if (resolved) {
          await this.repo.git.updateRef(
            `refs/remotes/${this.remoteName}/${branchName}`,
            info.commitSha,
          );
        }
      }
    }
  }

  private async acquireAdvisoryLock(deviceId: string): Promise<AdvisoryLock> {
    const lockId = `${deviceId}-${shortHash(`${Date.now()}:${Math.random()}`, 10)}`;

    for (let attempt = 0; attempt <= this.maxLockRetries; attempt += 1) {
      const existingRes = await this.store.read(LOCK_KEY);
      if (existingRes && existingRes.bytes.byteLength > 0) {
        try {
          const existing = AdvisoryLockSchema.parse(
            JSON.parse(new TextDecoder("utf-8").decode(existingRes.bytes)),
          );
          const expiresMs = Date.parse(existing.expiresAt);
          if (!Number.isNaN(expiresMs) && expiresMs > Date.now() && existing.lockId !== lockId) {
            if (attempt === this.maxLockRetries) {
              throw new OptimisticLockConflictError(
                `Remote "${this.remoteName}" is locked by device "${existing.owner}" until ${existing.expiresAt}.`,
                -1,
                -1,
              );
            }
            await Bun.sleep(150 * (attempt + 1));
            continue;
          }
        } catch (err) {
          if (err instanceof OptimisticLockConflictError) {
            throw err;
          }
        }
      }

      const now = Date.now();
      const lock: AdvisoryLock = {
        lockId,
        owner: deviceId,
        acquiredAt: new Date(now).toISOString(),
        expiresAt: new Date(now + this.lockLeaseMs).toISOString(),
      };
      await this.store.write(
        LOCK_KEY,
        new TextEncoder().encode(`${JSON.stringify(lock, null, 2)}\n`),
        { contentType: "application/json" },
      );

      const verifyRes = await this.store.read(LOCK_KEY);
      if (verifyRes && verifyRes.bytes.byteLength > 0) {
        try {
          const verified = AdvisoryLockSchema.parse(
            JSON.parse(new TextDecoder("utf-8").decode(verifyRes.bytes)),
          );
          if (verified.lockId === lockId) {
            return lock;
          }
        } catch {
          // retry
        }
      }
      await Bun.sleep(100 * (attempt + 1));
    }

    throw new OptimisticLockConflictError(
      `Failed to acquire advisory lock on remote "${this.remoteName}".`,
      -1,
      -1,
    );
  }

  private async releaseAdvisoryLock(lock: AdvisoryLock): Promise<void> {
    try {
      const currentRes = await this.store.read(LOCK_KEY);
      if (!currentRes || currentRes.bytes.byteLength === 0) return;
      const current = AdvisoryLockSchema.parse(
        JSON.parse(new TextDecoder("utf-8").decode(currentRes.bytes)),
      );
      if (current.lockId === lock.lockId) {
        await this.store.delete(LOCK_KEY);
      }
    } catch {
      // Best-effort cleanup
    }
  }

  async push(options?: StorageSyncOptions): Promise<StorageSyncResult> {
    this.repo.ensureInitialized();
    const config = this.repo.loadConfig();
    const branch = options?.branch ?? (await this.repo.git.getCurrentBranch()) ?? config.defaultBranch;
    const localCommit = await this.repo.git.resolveRef(`refs/heads/${branch}`);
    if (!localCommit) {
      throw new Error(`Local branch "${branch}" does not exist.`);
    }

    // Upload content-addressed blobs first (idempotent, lock-free)
    const up = await syncBlobsUp(this.repo, localCommit, this.blobStore);
    const blobsUploaded = up.uploaded;

    for (let attempt = 0; attempt <= this.maxLockRetries; attempt += 1) {
      const readRes = await this.readManifestWithEtag();
      const manifest = readRes?.manifest ?? null;
      const expectedEtag = readRes?.etag;
      const expectedGeneration = manifest?.generation ?? 0;

      if (manifest && manifest.bundles.length > 0) {
        await this.fetchManifestBundles(manifest);
      }

      const branchRefName = `refs/heads/${branch}`;
      const remoteEntry = manifest?.refs[branchRefName] ?? null;
      const remoteCommit = remoteEntry?.commitSha ?? null;

      const localTags = await this.repo.git.listTags("checkpoint/*");
      const newTags = localTags.filter((t) => {
        const tagRef = `refs/tags/${t.name}`;
        return manifest?.refs[tagRef]?.commitSha !== t.commitSha;
      });

      if (remoteCommit === localCommit && newTags.length === 0) {
        return {
          remoteName: this.remoteName,
          transportKind: this.kind,
          branch,
          updated: blobsUploaded > 0,
          localCommit,
          remoteCommit,
          diverged: false,
          blobsUploaded,
          manifestGeneration: expectedGeneration,
          message: "Already up to date.",
        };
      }

      let targetRefName = branchRefName;
      let diverged = false;
      let deviceBranchCreated: string | undefined;
      let baseSha: string | null = null;

      if (!remoteCommit || remoteCommit === localCommit) {
        baseSha = null;
      } else if (await this.repo.git.isAncestor(remoteCommit, localCommit)) {
        baseSha = remoteCommit;
      } else if (options?.force) {
        baseSha = null;
      } else if (await this.repo.git.isAncestor(localCommit, remoteCommit)) {
        return {
          remoteName: this.remoteName,
          transportKind: this.kind,
          branch,
          updated: blobsUploaded > 0,
          localCommit,
          remoteCommit,
          diverged: false,
          blobsUploaded,
          manifestGeneration: expectedGeneration,
          message: `Local branch "${branch}" is behind ${this.remoteName}/${branch}; run pull first.`,
        };
      } else {
        const autoFork = options?.autoForkOnDiverge !== false;
        if (!autoFork) {
          throw new Error(
            `Branch "${branch}" has diverged from ${this.remoteName}/${branch} (local ${localCommit.slice(0, 7)} vs remote ${remoteCommit.slice(0, 7)}).`,
          );
        }
        diverged = true;
        deviceBranchCreated = `device/${config.deviceId}/${branch}`;
        targetRefName = `refs/heads/${deviceBranchCreated}`;
        await this.repo.git.updateRef(targetRefName, localCommit);
        baseSha = await this.repo.git.mergeBase(localCommit, remoteCommit);
      }

      // Create immutable Git bundle
      const bundleId = `${localCommit.slice(0, 12)}-${shortHash(`${targetRefName}:${Date.now()}:${attempt}`, 6)}`;
      const bundleKey = `bundles/${bundleId}.bundle`;
      const cacheDir = join(this.repo.paths.bundlesCacheDir, this.remoteName);
      mkdirSync(cacheDir, { recursive: true });
      const localBundlePath = join(cacheDir, `${bundleId}.bundle`);

      const bundleRefs = [targetRefName, ...newTags.map((t) => `refs/tags/${t.name}`)];
      const revArgs =
        baseSha && baseSha !== localCommit && newTags.length === 0
          ? [`^${baseSha}`, targetRefName]
          : [...bundleRefs];

      await this.repo.git.createBundle(localBundlePath, revArgs);
      const bundleBytes = new Uint8Array(readFileSync(localBundlePath));
      const bundleSize = statSync(localBundlePath).size;

      // Upload immutable bundle before committing manifest
      await this.store.write(bundleKey, bundleBytes, {
        contentType: "application/octet-stream",
      });

      const buildNextManifest = (base: BundleManifest | null): BundleManifest => {
        const now = new Date().toISOString();
        const nextRefs: Record<string, BundleManifestRef> = {
          ...(base?.refs ?? {}),
          [targetRefName]: {
            commitSha: localCommit,
            bundleKey,
            updatedAt: now,
            deviceId: config.deviceId,
          },
        };
        for (const tag of newTags) {
          nextRefs[`refs/tags/${tag.name}`] = {
            commitSha: tag.commitSha,
            bundleKey,
            updatedAt: now,
            deviceId: config.deviceId,
          };
        }
        const nextBundles: BundleManifestEntry[] = [
          ...(base?.bundles ?? []),
          {
            key: bundleKey,
            baseSha: revArgs[0]?.startsWith("^") ? baseSha : null,
            headSha: localCommit,
            refs: bundleRefs,
            createdAt: now,
            deviceId: config.deviceId,
            sizeBytes: bundleSize,
          },
        ];
        return BundleManifestSchema.parse({
          schemaVersion: 1,
          generation: (base?.generation ?? 0) + 1,
          updatedAt: now,
          updatedBy: config.deviceId,
          defaultBranch: base?.defaultBranch ?? config.defaultBranch,
          refs: nextRefs,
          bundles: nextBundles,
        });
      };

      // Path A: Native HTTP ETag / If-Match atomic conditional write (zero lock-file overhead)
      const useConditionalEtag =
        Boolean(this.store.supportsConditionalWrite) && (manifest === null || Boolean(expectedEtag));

      if (useConditionalEtag) {
        const nextManifest = buildNextManifest(manifest);
        const manifestBytes = new TextEncoder().encode(`${JSON.stringify(nextManifest, null, 2)}\n`);
        try {
          await this.store.write(MANIFEST_KEY, manifestBytes, {
            contentType: "application/json",
            ...(manifest === null ? { ifNoneMatch: "*" } : { ifMatch: expectedEtag }),
          });
        } catch (err) {
          if (err instanceof PreconditionFailedError) {
            if (attempt === this.maxLockRetries) {
              throw new OptimisticLockConflictError(
                `Concurrent ETag conflict on "${this.remoteName}" after ${this.maxLockRetries + 1} attempts.`,
                expectedGeneration,
                expectedGeneration + 1,
              );
            }
            continue;
          }
          throw err;
        }

        const trackedBranch = deviceBranchCreated ?? branch;
        await this.repo.git.updateRef(
          `refs/remotes/${this.remoteName}/${trackedBranch}`,
          localCommit,
        );

        return {
          remoteName: this.remoteName,
          transportKind: this.kind,
          branch,
          updated: true,
          localCommit,
          remoteCommit: diverged ? remoteCommit : localCommit,
          diverged,
          deviceBranchCreated,
          blobsUploaded,
          manifestGeneration: nextManifest.generation,
          message: diverged
            ? `Diverged from ${this.remoteName}/${branch}; uploaded bundle to "${deviceBranchCreated}" (gen ${nextManifest.generation}).`
            : `Pushed bundle for ${branch} (${localCommit.slice(0, 7)}) to ${this.url} (gen ${nextManifest.generation}).`,
        };
      }

      // Path B: Advisory lease lock + manifest.generation CAS
      const lock = await this.acquireAdvisoryLock(config.deviceId);
      try {
        const latestManifest = await this.readManifest();
        const latestGeneration = latestManifest?.generation ?? 0;

        if (latestGeneration !== expectedGeneration) {
          if (attempt === this.maxLockRetries) {
            throw new OptimisticLockConflictError(
              `Concurrent update detected on "${this.remoteName}" (expected generation ${expectedGeneration}, found ${latestGeneration}).`,
              expectedGeneration,
              latestGeneration,
            );
          }
          continue;
        }

        const nextManifest = buildNextManifest(latestManifest);
        await this.store.write(
          MANIFEST_KEY,
          new TextEncoder().encode(`${JSON.stringify(nextManifest, null, 2)}\n`),
          { contentType: "application/json" },
        );

        const trackedBranch = deviceBranchCreated ?? branch;
        await this.repo.git.updateRef(
          `refs/remotes/${this.remoteName}/${trackedBranch}`,
          localCommit,
        );

        return {
          remoteName: this.remoteName,
          transportKind: this.kind,
          branch,
          updated: true,
          localCommit,
          remoteCommit: diverged ? remoteCommit : localCommit,
          diverged,
          deviceBranchCreated,
          blobsUploaded,
          manifestGeneration: nextManifest.generation,
          message: diverged
            ? `Diverged from ${this.remoteName}/${branch}; uploaded bundle to "${deviceBranchCreated}" (gen ${nextManifest.generation}).`
            : `Pushed bundle for ${branch} (${localCommit.slice(0, 7)}) to ${this.url} (gen ${nextManifest.generation}).`,
        };
      } finally {
        await this.releaseAdvisoryLock(lock);
      }
    }

    throw new OptimisticLockConflictError(
      `Push to "${this.remoteName}" failed after ${this.maxLockRetries + 1} optimistic lock retries.`,
      -1,
      -1,
    );
  }

  async pull(options?: StorageSyncOptions): Promise<StorageSyncResult> {
    this.repo.ensureInitialized();
    const config = this.repo.loadConfig();
    const branch = options?.branch ?? (await this.repo.git.getCurrentBranch()) ?? config.defaultBranch;

    const manifest = await this.readManifest();
    if (!manifest) {
      return {
        remoteName: this.remoteName,
        transportKind: this.kind,
        branch,
        updated: false,
        localCommit: await this.repo.git.resolveRef(`refs/heads/${branch}`),
        remoteCommit: null,
        diverged: false,
        blobsDownloaded: 0,
        manifestGeneration: 0,
        message: `Remote "${this.url}" is empty (no manifest.json yet).`,
      };
    }

    await this.fetchManifestBundles(manifest);

    const remoteEntry = manifest.refs[`refs/heads/${branch}`] ?? null;
    const remoteCommit = remoteEntry?.commitSha ?? null;
    const localCommit = await this.repo.git.resolveRef(`refs/heads/${branch}`);

    if (!remoteCommit) {
      return {
        remoteName: this.remoteName,
        transportKind: this.kind,
        branch,
        updated: false,
        localCommit,
        remoteCommit: null,
        diverged: false,
        blobsDownloaded: 0,
        manifestGeneration: manifest.generation,
        message: `Branch "${branch}" not found on remote "${this.remoteName}".`,
      };
    }

    const down = await syncBlobsDown(this.repo, remoteCommit, this.blobStore);
    const blobsDownloaded = down.downloaded;

    if (!localCommit) {
      await this.repo.git.createBranch(branch, { startPoint: remoteCommit, checkout: true });
      return {
        remoteName: this.remoteName,
        transportKind: this.kind,
        branch,
        updated: true,
        localCommit: remoteCommit,
        remoteCommit,
        diverged: false,
        blobsDownloaded,
        manifestGeneration: manifest.generation,
        message: `Checked out "${branch}" (${remoteCommit.slice(0, 7)}) from ${this.url}.`,
      };
    }

    if (localCommit === remoteCommit) {
      return {
        remoteName: this.remoteName,
        transportKind: this.kind,
        branch,
        updated: blobsDownloaded > 0,
        localCommit,
        remoteCommit,
        diverged: false,
        blobsDownloaded,
        manifestGeneration: manifest.generation,
        message: "Already up to date.",
      };
    }

    if (await this.repo.git.isAncestor(remoteCommit, localCommit)) {
      return {
        remoteName: this.remoteName,
        transportKind: this.kind,
        branch,
        updated: blobsDownloaded > 0,
        localCommit,
        remoteCommit,
        diverged: false,
        blobsDownloaded,
        manifestGeneration: manifest.generation,
        message: `Local "${branch}" is ahead of ${this.remoteName}/${branch}.`,
      };
    }

    if (await this.repo.git.isAncestor(localCommit, remoteCommit)) {
      const currentBranch = await this.repo.git.getCurrentBranch();
      if (currentBranch === branch) {
        await this.repo.git.fastForwardTo(remoteCommit);
      } else {
        await this.repo.git.updateRef(`refs/heads/${branch}`, remoteCommit);
      }
      return {
        remoteName: this.remoteName,
        transportKind: this.kind,
        branch,
        updated: true,
        localCommit: remoteCommit,
        remoteCommit,
        diverged: false,
        blobsDownloaded,
        manifestGeneration: manifest.generation,
        message: `Fast-forwarded "${branch}" to ${remoteCommit.slice(0, 7)} from ${this.url} (gen ${manifest.generation}).`,
      };
    }

    // Pristine empty device joining an existing remote repository -> safely adopt remote tip
    if (await canSafelyAdoptRemoteHistory(this.repo, localCommit, remoteCommit)) {
      await adoptRemoteBranchTip(this.repo, branch, remoteCommit);
      return {
        remoteName: this.remoteName,
        transportKind: this.kind,
        branch,
        updated: true,
        localCommit: remoteCommit,
        remoteCommit,
        diverged: false,
        blobsDownloaded,
        manifestGeneration: manifest.generation,
        message: `Joined remote repository: adopted ${this.remoteName}/${branch} (${remoteCommit.slice(0, 7)}, gen ${manifest.generation}).`,
      };
    }

    return {
      remoteName: this.remoteName,
      transportKind: this.kind,
      branch,
      updated: false,
      localCommit,
      remoteCommit,
      diverged: true,
      blobsDownloaded,
      manifestGeneration: manifest.generation,
      message: `Local "${branch}" (${localCommit.slice(0, 7)}) and ${this.remoteName}/${branch} (${remoteCommit.slice(0, 7)}) have diverged; run "huma merge ${this.remoteName}/${branch}".`,
    };
  }
}
