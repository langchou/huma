import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, posix } from "node:path";
import { z } from "zod";
import { type HumaRepository, shortHash } from "@huma/core";
import { adoptRemoteBranchTip, canSafelyAdoptRemoteHistory } from "./adopt.ts";
import { syncBlobsDown, syncBlobsUp } from "./blobs.ts";
import {
  createManifestKeyHint,
  decodeStoragePayload,
  encodeStoragePayload,
  type EncryptionSecretInput,
  MissingEncryptionKeyError,
  resolveRemoteEncryptionSecret,
  verifyManifestKeyHint,
  WrongEncryptionKeyError,
} from "./crypto-codec.ts";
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
  encrypted: z.boolean().optional(),
  keyHint: z.string().optional(),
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
  /** Enable automatic lossless `HUMACMP1` gzip framing on bundles and blobs (default `true`). */
  compress?: boolean;
  /** Explicit encryption passphrase for `HUMAENC1` AES-256-GCM encryption. */
  passphrase?: string;
  /** Alias for `passphrase`. */
  encryptionPassphrase?: string;
  /** Explicit 32-byte key (hex, base64, or `Uint8Array`) or passphrase for `HUMAENC1` encryption. */
  encryptionKey?: EncryptionSecretInput;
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
    const encoded = encodeStoragePayload(content, {
      compress: this.compress,
      secret: this.activeSecret(),
    });
    await this.store.write(this.blobKey(sha256), encoded, {
      contentType: "application/octet-stream",
    });
    this.knownPresent.add(sha256);
  }

  async get(sha256: string): Promise<Uint8Array | null> {
    const res = await this.store.read(this.blobKey(sha256));
    if (!res) {
      return null;
    }
    const plain = decodeStoragePayload(res.bytes, {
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
  ): Promise<void> {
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
        const rawBundleBytes = decodeStoragePayload(res.bytes, { secret });
        writeFileSync(localPath, rawBundleBytes);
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
    this.activeSyncOptions = options;
    try {
      const config = this.repo.loadConfig();
      const branch =
        options?.branch ?? (await this.repo.git.getCurrentBranch()) ?? config.defaultBranch;
      const localCommit = await this.repo.git.resolveRef(`refs/heads/${branch}`);
      if (!localCommit) {
        throw new Error(`Local branch "${branch}" does not exist.`);
      }

      const secret = this.resolveActiveSecret(options);

      // Check remote manifest encryption state BEFORE uploading any blobs so an unconfigured
      // client never leaks plaintext blobs into an encrypted remote bucket.
      const initialRead = await this.readManifestWithEtag();
      this.validateManifestEncryption(initialRead?.manifest ?? null, secret);

      // Upload content-addressed blobs (compressed & optionally encrypted)
      const up = await syncBlobsUp(this.repo, localCommit, this.blobStore);
      const blobsUploaded = up.uploaded;

      for (let attempt = 0; attempt <= this.maxLockRetries; attempt += 1) {
        const readRes = attempt === 0 ? initialRead : await this.readManifestWithEtag();
        const manifest = readRes?.manifest ?? null;
        const expectedEtag = readRes?.etag;
        const expectedGeneration = manifest?.generation ?? 0;

        this.validateManifestEncryption(manifest, secret);

        if (manifest && manifest.bundles.length > 0) {
          await this.fetchManifestBundles(manifest, secret);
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
            blobsUploaded,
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
            blobsUploaded,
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
          baseSha = await this.repo.git.mergeBase(localCommit, remoteCommit);
        }

        // Create immutable Git bundle locally, then frame with compression + optional encryption for wire storage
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
        const rawBundleBytes = new Uint8Array(readFileSync(localBundlePath));
        const wireBundleBytes = encodeStoragePayload(rawBundleBytes, {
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
            blobsUploaded,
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
            blobsUploaded,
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
          manifestGeneration: 0,
          encrypted: Boolean(secret),
          message: `Remote "${this.url}" is empty (no manifest.json yet).`,
        };
      }

      this.validateManifestEncryption(manifest, secret);
      await this.fetchManifestBundles(manifest, secret);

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
          encrypted: Boolean(manifest.encrypted),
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
          encrypted: Boolean(manifest.encrypted),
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
          encrypted: Boolean(manifest.encrypted),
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
          encrypted: Boolean(manifest.encrypted),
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
          encrypted: Boolean(manifest.encrypted),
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
          encrypted: Boolean(manifest.encrypted),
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
        encrypted: Boolean(manifest.encrypted),
        message: `Local "${branch}" (${localCommit.slice(0, 7)}) and ${this.remoteName}/${branch} (${remoteCommit.slice(0, 7)}) have diverged; run "huma merge ${this.remoteName}/${branch}".`,
      };
    } finally {
      this.activeSyncOptions = undefined;
    }
  }
}
