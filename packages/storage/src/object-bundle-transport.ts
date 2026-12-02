import { existsSync, mkdirSync } from "node:fs";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join, posix } from "node:path";
import { z } from "zod";
import {
  getBlobCacheAbsPath,
  type HumaRepository,
  reconcileBranches,
  shortHash,
} from "@huma/core";
import { adoptRemoteBranchTip, canSafelyAdoptRemoteHistory } from "./adopt.ts";
import {
  collectBlobPointersAtRef,
  resolveSyncConcurrency,
  runWithConcurrency,
  syncBlobsDown,
  syncBlobsDownForRefs,
  syncBlobsUp,
} from "./blobs.ts";
import {
  createManifestKeyHint,
  decodeStorageObjectAsync,
  encodeStorageObjectAsync,
  type EncryptionSecretInput,
  MissingEncryptionKeyError,
  resolveRemoteEncryptionSecret,
  verifyManifestKeyHint,
  WrongEncryptionKeyError,
} from "./crypto-codec.ts";
import {
  type BlobStore,
  type FetchBlobsForRefResult,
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

export const BundleManifestBlobSchema = z.object({
  sizeBytes: z.number().int().nonnegative(),
  uploadedAt: z.string().datetime(),
});
export type BundleManifestBlob = z.infer<typeof BundleManifestBlobSchema>;

export const BundleManifestSchema = z.object({
  schemaVersion: z.literal(1).default(1),
  generation: z.number().int().nonnegative(),
  updatedAt: z.string().datetime(),
  updatedBy: z.string().min(1),
  defaultBranch: z.string().min(1).default("main"),
  encrypted: z.boolean().optional(),
  keyHint: z.string().optional(),
  refs: z.record(z.string(), BundleManifestRefSchema).default({}),
  bundles: z.array(BundleManifestEntrySchema).default([]),
  blobs: z.record(z.string(), BundleManifestBlobSchema).default({}),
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
  /** Enable automatic lossless `HUMACMP1` gzip framing on bundles and blobs (default `true`). */
  compress?: boolean;
  /** Explicit encryption passphrase for `HUMAENC1` AES-256-GCM encryption. */
  passphrase?: string;
  /** Alias for `passphrase`. */
  encryptionPassphrase?: string;
  /** Explicit 32-byte key (hex, base64, or `Uint8Array`) or passphrase for `HUMAENC1` encryption. */
  encryptionKey?: EncryptionSecretInput;
  /** Bounded concurrency for parallel blob/bundle transfers (default 6 or HUMA_SYNC_CONCURRENCY). */
  concurrency?: number;
}

export interface ObjectBlobStoreOptions {
  compress?: boolean;
  secret?: EncryptionSecretInput | null;
  resolveSecret?: () => EncryptionSecretInput | null | undefined;
}

const MANIFEST_KEY = "manifest.json";
const LOCK_KEY = "locks/sync.lock.json";

export class ObjectBlobStore implements BlobStore {
  private readonly store: RemoteObjectStore;
  private readonly knownPresent = new Set<string>();
  private readonly compress: boolean;
  private readonly secret?: EncryptionSecretInput | null;
  private readonly resolveSecret?: () => EncryptionSecretInput | null | undefined;

  constructor(store: RemoteObjectStore, options?: ObjectBlobStoreOptions) {
    this.store = store;
    this.compress = options?.compress !== false;
    this.secret = options?.secret;
    this.resolveSecret = options?.resolveSecret;
  }

  private activeSecret(): EncryptionSecretInput | null {
    return this.resolveSecret?.() ?? this.secret ?? null;
  }

  private blobKey(sha256: string): string {
    return posix.join("blobs", "sha256", sha256.slice(0, 2), sha256);
  }

  /**
   * Seeds the in-memory `knownPresent` set from remote `manifest.json` blob index so
   * already-uploaded blobs take zero remote `exists()` / `get` calls.
   */
  seedKnownPresent(sha256s: Iterable<string>): void {
    for (const sha of sha256s) {
      if (sha) {
        this.knownPresent.add(sha);
      }
    }
  }

  isKnownPresent(sha256: string): boolean {
    return this.knownPresent.has(sha256);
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

  async putWithMetrics(
    sha256: string,
    content: Uint8Array,
  ): Promise<{ rawBytes: number; wireBytes: number }> {
    const encoded = await encodeStorageObjectAsync(content, {
      compress: this.compress,
      secret: this.activeSecret(),
    });
    await this.store.write(this.blobKey(sha256), encoded, {
      contentType: "application/octet-stream",
    });
    this.knownPresent.add(sha256);
    return { rawBytes: content.byteLength, wireBytes: encoded.byteLength };
  }

  async put(sha256: string, content: Uint8Array): Promise<void> {
    await this.putWithMetrics(sha256, content);
  }

  async get(sha256: string): Promise<Uint8Array | null> {
    const res = await this.store.read(this.blobKey(sha256));
    if (!res) {
      return null;
    }
    const plain = await decodeStorageObjectAsync(res.bytes, {
      secret: this.activeSecret(),
    });
    this.knownPresent.add(sha256);
    return plain;
  }

  async delete(sha256: string): Promise<void> {
    await this.store.delete(this.blobKey(sha256));
    this.knownPresent.delete(sha256);
  }
}

/**
 * Generic Git-Bundle + Content-Addressed Blob transport backed by any `RemoteObjectStore`
 * (Cloudflare R2, WebDAV, S3/R2, rclone, etc.), supporting native HTTP ETag CAS, advisory lease CAS,
 * built-in lossless `HUMACMP1` compression, and optional client-side `HUMAENC1` AES-256-GCM encryption.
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
  protected readonly compress: boolean;
  protected readonly explicitSecret?: EncryptionSecretInput;
  protected readonly concurrency?: number;
  private activeSyncOptions?: StorageSyncOptions;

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
    this.compress = options?.compress !== false;
    this.explicitSecret =
      options?.encryptionKey ?? options?.encryptionPassphrase ?? options?.passphrase;
    this.concurrency = options?.concurrency;
    this.blobStore = new ObjectBlobStore(store, {
      compress: this.compress,
      resolveSecret: () => this.resolveActiveSecret(this.activeSyncOptions),
    });
    this.lockLeaseMs = options?.lockLeaseMs ?? 30_000;
    this.maxLockRetries = options?.maxLockRetries ?? 3;
  }

  protected resolveActiveSecret(syncOptions?: StorageSyncOptions): EncryptionSecretInput | null {
    const syncExplicit =
      syncOptions?.encryptionKey ?? syncOptions?.encryptionPassphrase ?? syncOptions?.passphrase;
    return resolveRemoteEncryptionSecret({
      explicitSecret: syncExplicit ?? this.explicitSecret,
      repo: this.repo,
      remoteName: this.remoteName,
    });
  }

  protected validateManifestEncryption(
    manifest: BundleManifest | null,
    secret: EncryptionSecretInput | null,
  ): void {
    if (!manifest?.encrypted) {
      return;
    }
    if (secret === null) {
      throw new MissingEncryptionKeyError(
        `Remote "${this.remoteName}" (${this.url}) is end-to-end encrypted. Provide --passphrase, save a passphrase in ~/.huma/credentials.json, or set HUMA_PASSPHRASE / HUMA_ENCRYPTION_KEY.`,
      );
    }
    if (manifest.keyHint && !verifyManifestKeyHint(secret, manifest.keyHint)) {
      throw new WrongEncryptionKeyError(
        `Incorrect encryption passphrase or key for remote "${this.remoteName}" (${this.url}): key fingerprint does not match manifest.`,
      );
    }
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

  private async fetchManifestBundles(
    manifest: BundleManifest,
    secret: EncryptionSecretInput | null,
    concurrency: number,
  ): Promise<void> {
    const cacheDir = join(this.repo.paths.bundlesCacheDir, this.remoteName);
    await mkdir(cacheDir, { recursive: true });

    // Phase 1: Download & decode all uncached bundles in parallel
    const missingBundles: Array<{ key: string; localPath: string }> = [];
    const seenMissing = new Set<string>();
    for (const bundle of manifest.bundles) {
      const localName = bundle.key.replace(/^bundles\//, "").replace(/\//g, "_");
      const localPath = join(cacheDir, localName);
      if (!existsSync(localPath) && !seenMissing.has(bundle.key)) {
        seenMissing.add(bundle.key);
        missingBundles.push({ key: bundle.key, localPath });
      }
    }

    if (missingBundles.length > 0) {
      await runWithConcurrency(missingBundles, concurrency, async ({ key, localPath }) => {
        const res = await this.store.read(key);
        if (!res) {
          throw new Error(`Failed to download remote bundle "${key}" from ${this.url}.`);
        }
        const rawBundleBytes = await decodeStorageObjectAsync(res.bytes, { secret });
        await writeFile(localPath, rawBundleBytes);
      });
    }

    // Phase 2: Sequentially fetch cached bundles in manifest order so incremental bundle prerequisites resolve cleanly
    for (const bundle of manifest.bundles) {
      const localName = bundle.key.replace(/^bundles\//, "").replace(/\//g, "_");
      const localPath = join(cacheDir, localName);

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
    this.activeSyncOptions = options;
    const startedAt = Date.now();
    const concurrency = resolveSyncConcurrency(options?.concurrency ?? this.concurrency);
    try {
      const config = this.repo.loadConfig();
      const branch =
        options?.branch ?? (await this.repo.git.getCurrentBranch()) ?? config.defaultBranch;
      const localCommit = await this.repo.git.resolveRef(`refs/heads/${branch}`);
      if (!localCommit) {
        throw new Error(`Local branch "${branch}" does not exist.`);
      }

      const secret = this.resolveActiveSecret(options);

      // Check remote manifest encryption state AND seed blob index BEFORE uploading any blobs:
      // 1. Ensures an unconfigured client never leaks plaintext blobs into an encrypted remote bucket.
      // 2. Seeds `ObjectBlobStore.knownPresent` from `manifest.blobs` so already-uploaded blobs
      //    take ZERO remote `exists()` / `get` calls!
      const initialRead = await this.readManifestWithEtag();
      this.validateManifestEncryption(initialRead?.manifest ?? null, secret);
      if (initialRead?.manifest?.blobs) {
        this.blobStore.seedKnownPresent(Object.keys(initialRead.manifest.blobs));
      }

      // Upload missing content-addressed blobs concurrently (async compress + encrypt + put)
      const up = await syncBlobsUp(this.repo, localCommit, this.blobStore, { concurrency });
      const blobsUploaded = up.uploaded;
      const blobMetrics = {
        blobsUploaded,
        blobsSkippedExisting: up.blobsSkippedExisting,
        ...(up.missingLocal.length > 0 ? { missingLocalBlobs: up.missingLocal } : {}),
        rawBytesUploaded: up.rawBytesUploaded,
        wireBytesUploaded: up.wireBytesUploaded,
      };

      for (let attempt = 0; attempt <= this.maxLockRetries; attempt += 1) {
        const readRes = attempt === 0 ? initialRead : await this.readManifestWithEtag();
        const manifest = readRes?.manifest ?? null;
        const expectedEtag = readRes?.etag;
        const expectedGeneration = manifest?.generation ?? 0;

        this.validateManifestEncryption(manifest, secret);
        if (manifest?.blobs) {
          this.blobStore.seedKnownPresent(Object.keys(manifest.blobs));
        }

        if (manifest && manifest.bundles.length > 0) {
          await this.fetchManifestBundles(manifest, secret, concurrency);
        }

        const branchRefName = `refs/heads/${branch}`;
        const remoteEntry = manifest?.refs[branchRefName] ?? null;
        const remoteCommit = remoteEntry?.commitSha ?? null;

        const localTags = await this.repo.git.listTags("checkpoint/*");
        const newTags = localTags.filter((t) => {
          const tagRef = `refs/tags/${t.name}`;
          return manifest?.refs[tagRef]?.commitSha !== t.commitSha;
        });

        const shouldUpgradeManifestEncryption = Boolean(secret && !manifest?.encrypted);

        if (remoteCommit === localCommit && newTags.length === 0 && !shouldUpgradeManifestEncryption) {
          return {
            remoteName: this.remoteName,
            transportKind: this.kind,
            branch,
            updated: blobsUploaded > 0,
            localCommit,
            remoteCommit,
            diverged: false,
            ...blobMetrics,
            durationMs: Date.now() - startedAt,
            manifestGeneration: expectedGeneration,
            encrypted: Boolean(secret || manifest?.encrypted),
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
            ...blobMetrics,
            durationMs: Date.now() - startedAt,
            manifestGeneration: expectedGeneration,
            encrypted: Boolean(secret || manifest?.encrypted),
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

          // Compare against the existing device branch tip on remote so unchanged diverged
          // branches do NOT re-upload identical multi-MB bundles on every sync tick, and
          // incremental advances only bundle commits since the previous device branch tip.
          const existingDeviceTip = manifest?.refs[targetRefName]?.commitSha ?? null;
          if (
            existingDeviceTip === localCommit &&
            newTags.length === 0 &&
            !shouldUpgradeManifestEncryption
          ) {
            await this.repo.git.updateRef(
              `refs/remotes/${this.remoteName}/${deviceBranchCreated}`,
              localCommit,
            );
            return {
              remoteName: this.remoteName,
              transportKind: this.kind,
              branch,
              updated: blobsUploaded > 0,
              localCommit,
              remoteCommit,
              diverged: true,
              deviceBranchCreated,
              ...blobMetrics,
              durationMs: Date.now() - startedAt,
              manifestGeneration: expectedGeneration,
              encrypted: Boolean(secret || manifest?.encrypted),
              message: `Already up to date on device branch "${deviceBranchCreated}" (${localCommit.slice(0, 7)}).`,
            };
          }

          if (
            existingDeviceTip &&
            (await this.repo.git.isAncestor(existingDeviceTip, localCommit))
          ) {
            baseSha = existingDeviceTip;
          } else {
            baseSha = await this.repo.git.mergeBase(localCommit, remoteCommit);
          }
        }

        // Create immutable Git bundle locally, then frame with async compression + optional encryption for wire storage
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
        const rawBundleBytes = new Uint8Array(await readFile(localBundlePath));
        const wireBundleBytes = await encodeStorageObjectAsync(rawBundleBytes, {
          compress: this.compress,
          secret,
        });

        // Upload immutable bundle before committing manifest
        await this.store.write(bundleKey, wireBundleBytes, {
          contentType: "application/octet-stream",
        });

        const buildNextManifest = (base: BundleManifest | null): BundleManifest => {
          this.validateManifestEncryption(base, secret);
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
              sizeBytes: wireBundleBytes.byteLength,
            },
          ];

          const nextBlobs: Record<string, BundleManifestBlob> = {
            ...(base?.blobs ?? {}),
          };
          for (const existingBlob of up.confirmedExistingBlobs) {
            if (!nextBlobs[existingBlob.sha256]) {
              nextBlobs[existingBlob.sha256] = {
                sizeBytes: existingBlob.sizeBytes,
                uploadedAt: now,
              };
            }
          }
          for (const uploadedBlob of up.uploadedBlobs) {
            nextBlobs[uploadedBlob.sha256] = {
              sizeBytes: uploadedBlob.sizeBytes,
              uploadedAt: uploadedBlob.uploadedAt,
            };
          }

          const encryptionFields =
            secret !== null
              ? {
                  encrypted: true,
                  keyHint:
                    base?.encrypted && base.keyHint && verifyManifestKeyHint(secret, base.keyHint)
                      ? base.keyHint
                      : createManifestKeyHint(secret),
                }
              : {};

          return BundleManifestSchema.parse({
            schemaVersion: 1,
            generation: (base?.generation ?? 0) + 1,
            updatedAt: now,
            updatedBy: config.deviceId,
            defaultBranch: base?.defaultBranch ?? config.defaultBranch,
            ...encryptionFields,
            refs: nextRefs,
            bundles: nextBundles,
            blobs: nextBlobs,
          });
        };

        // Path A: Native HTTP ETag / If-Match atomic conditional write (zero lock-file overhead)
        const useConditionalEtag =
          Boolean(this.store.supportsConditionalWrite) &&
          (manifest === null || Boolean(expectedEtag));

        if (useConditionalEtag) {
          const nextManifest = buildNextManifest(manifest);
          const manifestBytes = new TextEncoder().encode(
            `${JSON.stringify(nextManifest, null, 2)}\n`,
          );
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
            ...blobMetrics,
            durationMs: Date.now() - startedAt,
            manifestGeneration: nextManifest.generation,
            encrypted: Boolean(nextManifest.encrypted),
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
            ...blobMetrics,
            durationMs: Date.now() - startedAt,
            manifestGeneration: nextManifest.generation,
            encrypted: Boolean(nextManifest.encrypted),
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
    } finally {
      this.activeSyncOptions = undefined;
    }
  }

  async pull(options?: StorageSyncOptions): Promise<StorageSyncResult> {
    this.repo.ensureInitialized();
    this.activeSyncOptions = options;
    const startedAt = Date.now();
    const concurrency = resolveSyncConcurrency(options?.concurrency ?? this.concurrency);
    try {
      const config = this.repo.loadConfig();
      const branch =
        options?.branch ?? (await this.repo.git.getCurrentBranch()) ?? config.defaultBranch;

      const secret = this.resolveActiveSecret(options);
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
          durationMs: Date.now() - startedAt,
          manifestGeneration: 0,
          encrypted: Boolean(secret),
          message: `Remote "${this.url}" is empty (no manifest.json yet).`,
        };
      }

      this.validateManifestEncryption(manifest, secret);
      if (manifest.blobs) {
        this.blobStore.seedKnownPresent(Object.keys(manifest.blobs));
      }
      await this.fetchManifestBundles(manifest, secret, concurrency);

      // Collect all fetched branch commits (including `refs/heads/device/*` branches!) so
      // diverged device branches never leave `.huma-blob.json` pointers uncached on other machines.
      const blobSyncCommitShas: string[] = [];
      const seenCommitShas = new Set<string>();
      const addCommitForBlobSync = async (sha: string | null | undefined) => {
        if (!sha || seenCommitShas.has(sha)) return;
        const resolved = await this.repo.git.resolveRef(sha);
        if (resolved) {
          seenCommitShas.add(resolved);
          blobSyncCommitShas.push(resolved);
        }
      };

      const remoteEntry = manifest.refs[`refs/heads/${branch}`] ?? null;
      const remoteCommit = remoteEntry?.commitSha ?? null;
      const localCommit = await this.repo.git.resolveRef(`refs/heads/${branch}`);

      await addCommitForBlobSync(remoteCommit);
      for (const [refName, info] of Object.entries(manifest.refs)) {
        if (refName.startsWith("refs/heads/")) {
          await addCommitForBlobSync(info.commitSha);
        }
      }

      const down = await syncBlobsDownForRefs(
        this.repo,
        blobSyncCommitShas,
        this.blobStore,
        { concurrency },
      );
      const blobsDownloaded = down.downloaded;
      const missingRemoteExtra =
        down.missingRemote.length > 0 ? { missingRemoteBlobs: down.missingRemote } : {};

      const autoMerge = options?.autoMerge !== false;
      const mergedRefs: string[] = [];
      let conflictsAutoResolved = 0;

      const buildPullResult = (fields: {
        updated: boolean;
        localCommit: string | null;
        remoteCommit: string | null;
        diverged: boolean;
        message: string;
      }): StorageSyncResult => ({
        remoteName: this.remoteName,
        transportKind: this.kind,
        branch,
        updated: fields.updated,
        localCommit: fields.localCommit,
        remoteCommit: fields.remoteCommit,
        diverged: fields.diverged,
        merged: mergedRefs.length > 0,
        ...(mergedRefs.length > 0 ? { mergedRefs, conflictsAutoResolved } : {}),
        blobsDownloaded,
        ...missingRemoteExtra,
        durationMs: Date.now() - startedAt,
        manifestGeneration: manifest.generation,
        encrypted: Boolean(manifest.encrypted),
        message: fields.message,
      });

      const finishWithDeviceFold = async (
        initialHeadCommit: string,
        initialUpdated: boolean,
        initialMessage: string,
      ): Promise<StorageSyncResult> => {
        let headCommit = initialHeadCommit;
        let updated = initialUpdated;

        if (autoMerge) {
          const folded = await autoFoldRemoteDeviceBranches(
            this.repo,
            this.remoteName,
            branch,
            headCommit,
            { concurrency },
          );
          if (folded.mergedRefs.length > 0) {
            headCommit = folded.headCommit;
            updated = true;
            mergedRefs.push(...folded.mergedRefs);
            conflictsAutoResolved += folded.conflictsAutoResolved;
          }
        }

        const finalMessage =
          mergedRefs.length > 0
            ? `Auto-merged ${mergedRefs.join(", ")} into "${branch}" (${headCommit.slice(0, 7)})${conflictsAutoResolved > 0 ? `, resolved ${conflictsAutoResolved} conflict(s)` : ""} (gen ${manifest.generation}).`
            : initialMessage;

        return buildPullResult({
          updated,
          localCommit: headCommit,
          remoteCommit,
          diverged: false,
          message: finalMessage,
        });
      };

      if (!remoteCommit) {
        return buildPullResult({
          updated: blobsDownloaded > 0,
          localCommit,
          remoteCommit: null,
          diverged: false,
          message: `Branch "${branch}" not found on remote "${this.remoteName}".`,
        });
      }

      if (!localCommit) {
        await this.repo.git.createBranch(branch, { startPoint: remoteCommit, checkout: true });
        return finishWithDeviceFold(
          remoteCommit,
          true,
          `Checked out "${branch}" (${remoteCommit.slice(0, 7)}) from ${this.url}.`,
        );
      }

      if (localCommit === remoteCommit) {
        return finishWithDeviceFold(localCommit, blobsDownloaded > 0, "Already up to date.");
      }

      if (await this.repo.git.isAncestor(remoteCommit, localCommit)) {
        return finishWithDeviceFold(
          localCommit,
          blobsDownloaded > 0,
          `Local "${branch}" is ahead of ${this.remoteName}/${branch}.`,
        );
      }

      if (await this.repo.git.isAncestor(localCommit, remoteCommit)) {
        const currentBranch = await this.repo.git.getCurrentBranch();
        if (currentBranch === branch) {
          await this.repo.git.fastForwardTo(remoteCommit);
        } else {
          await this.repo.git.updateRef(`refs/heads/${branch}`, remoteCommit);
        }
        return finishWithDeviceFold(
          remoteCommit,
          true,
          `Fast-forwarded "${branch}" to ${remoteCommit.slice(0, 7)} from ${this.url} (gen ${manifest.generation}).`,
        );
      }

      // Pristine empty device joining an existing remote repository -> safely adopt remote tip
      if (await canSafelyAdoptRemoteHistory(this.repo, localCommit, remoteCommit)) {
        await adoptRemoteBranchTip(this.repo, branch, remoteCommit);
        return finishWithDeviceFold(
          remoteCommit,
          true,
          `Joined remote repository: adopted ${this.remoteName}/${branch} (${remoteCommit.slice(0, 7)}, gen ${manifest.generation}).`,
        );
      }

      // True divergence -> automatically reconcile cleanly via structural 3-way merge when enabled
      if (autoMerge) {
        const currentBranch = await this.repo.git.getCurrentBranch();
        if (currentBranch === branch) {
          const remoteLabel = `${this.remoteName}/${branch}`;
          const mergeRes = await reconcileBranches(this.repo, remoteCommit, {
            oursBranch: branch,
            theirsLabel: remoteLabel,
          });
          if (mergeRes.merged && mergeRes.mergeCommit) {
            mergedRefs.push(remoteLabel);
            conflictsAutoResolved += mergeRes.conflictsResolved;
            return finishWithDeviceFold(mergeRes.mergeCommit, true, mergeRes.message);
          }
          if (mergeRes.skippedDirty) {
            return buildPullResult({
              updated: false,
              localCommit,
              remoteCommit,
              diverged: true,
              message: `Local "${branch}" (${localCommit.slice(0, 7)}) and ${remoteLabel} (${remoteCommit.slice(0, 7)}) have diverged (auto-merge skipped: uncommitted changes in repository). Commit changes and run "huma merge ${remoteLabel}".`,
            });
          }
        } else {
          return buildPullResult({
            updated: false,
            localCommit,
            remoteCommit,
            diverged: true,
            message: `Local "${branch}" (${localCommit.slice(0, 7)}) and ${this.remoteName}/${branch} (${remoteCommit.slice(0, 7)}) have diverged (auto-merge skipped: currently on "${currentBranch ?? "detached HEAD"}"). Switch to "${branch}" and run "huma merge ${this.remoteName}/${branch}".`,
          });
        }
      }

      return buildPullResult({
        updated: false,
        localCommit,
        remoteCommit,
        diverged: true,
        message: `Local "${branch}" (${localCommit.slice(0, 7)}) and ${this.remoteName}/${branch} (${remoteCommit.slice(0, 7)}) have diverged; run "huma merge ${this.remoteName}/${branch}".`,
      });
    } finally {
      this.activeSyncOptions = undefined;
    }
  }

  /**
   * On-demand blob download for a specific commit or Git ref (e.g. when `huma checkout`
   * restores a session from a remote `device/*` branch or after cache pruning).
   */
  async fetchBlobsForRef(
    ref: string,
    options?: StorageSyncOptions,
  ): Promise<FetchBlobsForRefResult> {
    this.repo.ensureInitialized();
    this.activeSyncOptions = options;
    const concurrency = resolveSyncConcurrency(options?.concurrency ?? this.concurrency);
    try {
      const secret = this.resolveActiveSecret(options);
      const manifest = await this.readManifest();
      this.validateManifestEncryption(manifest, secret);
      if (manifest?.blobs) {
        this.blobStore.seedKnownPresent(Object.keys(manifest.blobs));
      }

      const resolved = (await this.repo.git.resolveRef(ref)) ?? ref;
      const down = await syncBlobsDown(this.repo, resolved, this.blobStore, { concurrency });
      return {
        downloaded: down.downloaded,
        skippedLocal: down.skippedLocal,
        missingRemote: down.missingRemote,
      };
    } finally {
      this.activeSyncOptions = undefined;
    }
  }
}

export interface AutoFoldDeviceBranchesResult {
  headCommit: string;
  mergedRefs: string[];
  conflictsAutoResolved: number;
  skippedDirty: boolean;
}

async function hasAllBlobsCachedLocally(
  repo: HumaRepository,
  ref: string,
  concurrency?: number,
): Promise<boolean> {
  const pointers = await collectBlobPointersAtRef(repo, ref, { concurrency });
  for (const entry of pointers) {
    if (!existsSync(getBlobCacheAbsPath(repo.paths, entry.pointer.sha256))) {
      return false;
    }
  }
  return true;
}

/**
 * Automatically folds any fetched `refs/remotes/<remote>/device/<id>/<branch>` tips that are
 * not yet ancestors of `HEAD` (and whose referenced blobs are already cached locally) back into
 * `branch` via lossless structural 3-way merge. Only runs when checked out on `branch` with a
 * clean working tree.
 */
export async function autoFoldRemoteDeviceBranches(
  repo: HumaRepository,
  remoteName: string,
  branch: string,
  initialHeadCommit: string,
  options?: { concurrency?: number },
): Promise<AutoFoldDeviceBranchesResult> {
  let headCommit = initialHeadCommit;
  const mergedRefs: string[] = [];
  let conflictsAutoResolved = 0;

  const currentBranch = await repo.git.getCurrentBranch();
  if (currentBranch !== branch) {
    return { headCommit, mergedRefs, conflictsAutoResolved, skippedDirty: false };
  }

  const status = await repo.git.status();
  if (!status.isClean || (await repo.git.isMergeInProgress())) {
    return { headCommit, mergedRefs, conflictsAutoResolved, skippedDirty: true };
  }

  const prefix = `refs/remotes/${remoteName}/device/`;
  const branchSuffix = `/${branch}`;
  const allDeviceRefs = await repo.git.listRefs(`refs/remotes/${remoteName}/device`);

  const candidates = Object.entries(allDeviceRefs)
    .filter(([refName]) => {
      if (!refName.startsWith(prefix) || !refName.endsWith(branchSuffix)) {
        return false;
      }
      const deviceSegment = refName.slice(prefix.length, refName.length - branchSuffix.length);
      return deviceSegment.length > 0 && !deviceSegment.includes("/");
    })
    .sort(([a], [b]) => a.localeCompare(b));

  for (const [fullRef, tipSha] of candidates) {
    if (tipSha === headCommit || (await repo.git.isAncestor(tipSha, headCommit))) {
      continue;
    }

    if (!(await hasAllBlobsCachedLocally(repo, tipSha, options?.concurrency))) {
      continue;
    }

    const shortRef = fullRef.slice("refs/remotes/".length);
    const foldRes = await reconcileBranches(repo, tipSha, {
      oursBranch: branch,
      theirsLabel: shortRef,
    });

    if (foldRes.skippedDirty) {
      return { headCommit, mergedRefs, conflictsAutoResolved, skippedDirty: true };
    }

    if (foldRes.merged && foldRes.mergeCommit) {
      headCommit = foldRes.mergeCommit;
      mergedRefs.push(shortRef);
      conflictsAutoResolved += foldRes.conflictsResolved;
    }
  }

  return { headCommit, mergedRefs, conflictsAutoResolved, skippedDirty: false };
}
