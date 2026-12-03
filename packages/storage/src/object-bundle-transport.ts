import { existsSync, mkdirSync } from "node:fs";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, posix, resolve } from "node:path";
import { z } from "zod";
import {
  getBlobCacheAbsPath,
  type HumaRepository,
  reconcileBranches,
  type RemoteQuotaPolicyInput,
  shortHash,
} from "@huma/core";
import { adoptRemoteBranchTip, canSafelyAdoptRemoteHistory } from "./adopt.ts";
import {
  collectBlobPointersAtRef,
  type ConfirmedBlobRecord,
  resolveSyncConcurrency,
  runWithConcurrency,
  syncBlobsDown,
  syncBlobsDownForRefs,
  type UploadedBlobRecord,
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
  collectReferencedBlobShas,
  collectRequiredBundleKeys,
  computeRemoteQuotaFromManifest,
  computeStorageQuotaStatus,
  formatQuotaBytes,
  getManifestBlobStoredBytes,
  inspectManifestRefs,
  resolveRemoteQuotaPolicy,
} from "./quota.ts";
import {
  type BlobStore,
  type FetchBlobsForRefResult,
  type MeasureQuotaOptions,
  OptimisticLockConflictError,
  PreconditionFailedError,
  type RemoteObjectStore,
  type RemoteQuotaReport,
  type RemoteRotateOptions,
  type RemoteRotateResult,
  type ResolvedRemoteQuotaPolicy,
  StorageQuotaExceededError,
  type StorageQuotaStatus,
  type StorageSyncOptions,
  type StorageSyncResult,
  type StorageSyncRotationSummary,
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
  wireBytes: z.number().int().nonnegative().optional(),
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
  /** Optional gentle sleep (ms) between blob transfers during low-impact background syncs (default: 0). */
  pacingDelayMs?: number;
  /** Optional per-remote quota & rotation policy (auto-loaded from config when omitted). */
  quotaPolicy?: RemoteQuotaPolicyInput | null;
}

export interface ObjectBlobStoreOptions {
  compress?: boolean;
  secret?: EncryptionSecretInput | null;
  resolveSecret?: () => EncryptionSecretInput | null | undefined;
}

const MANIFEST_KEY = "manifest.json";
const LOCK_KEY = "locks/sync.lock.json";

function isRemoteNotFoundError(err: unknown): boolean {
  if (!(err instanceof Error)) {
    return false;
  }
  return /\b404\b|not found|no such key|nosuchkey|does not exist|\b10007\b/i.test(err.message);
}

async function safeDeleteRemoteObject(store: RemoteObjectStore, key: string): Promise<boolean> {
  return safeDeleteRemoteObjectWithRetry(store, key, 1);
}

async function safeDeleteRemoteObjectWithRetry(
  store: RemoteObjectStore,
  key: string,
  maxAttempts = 3,
): Promise<boolean> {
  for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
    try {
      await store.delete(key);
      return true;
    } catch (err) {
      if (isRemoteNotFoundError(err)) {
        return true;
      }
      if (attempt < maxAttempts) {
        await Bun.sleep(40 * attempt);
      }
    }
  }
  return false;
}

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

  getBlobKey(sha256: string): string {
    return this.blobKey(sha256);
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

  forgetKnownPresent(sha256: string): void {
    this.knownPresent.delete(sha256);
  }

  clearKnownPresent(): void {
    this.knownPresent.clear();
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

  async encodeBlob(content: Uint8Array): Promise<Uint8Array> {
    return encodeStorageObjectAsync(content, {
      compress: this.compress,
      secret: this.activeSecret(),
    });
  }

  async putEncoded(sha256: string, encoded: Uint8Array): Promise<void> {
    await this.store.write(this.blobKey(sha256), encoded, {
      contentType: "application/octet-stream",
    });
    this.knownPresent.add(sha256);
  }

  async putWithMetrics(
    sha256: string,
    content: Uint8Array,
  ): Promise<{ rawBytes: number; wireBytes: number }> {
    const encoded = await this.encodeBlob(content);
    await this.putEncoded(sha256, encoded);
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
  protected readonly pacingDelayMs?: number;
  protected readonly quotaPolicy?: RemoteQuotaPolicyInput | null;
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
    this.pacingDelayMs = options?.pacingDelayMs;
    this.quotaPolicy = options?.quotaPolicy;
    this.blobStore = new ObjectBlobStore(store, {
      compress: this.compress,
      resolveSecret: () => this.resolveActiveSecret(this.activeSyncOptions),
    });
    this.lockLeaseMs = options?.lockLeaseMs ?? 30_000;
    this.maxLockRetries = options?.maxLockRetries ?? 3;
  }

  protected getResolvedQuotaPolicy(
    override?: RemoteQuotaPolicyInput | null,
  ): ResolvedRemoteQuotaPolicy {
    if (override !== undefined) {
      return resolveRemoteQuotaPolicy(override);
    }
    if (this.quotaPolicy !== undefined) {
      return resolveRemoteQuotaPolicy(this.quotaPolicy);
    }
    try {
      const config = this.repo.loadConfig();
      return resolveRemoteQuotaPolicy(config.remotes[this.remoteName]?.quota);
    } catch {
      return resolveRemoteQuotaPolicy(null);
    }
  }

  private buildQuotaStatusFromManifest(
    manifest: BundleManifest | null,
    manifestBytes: number,
    policy: ResolvedRemoteQuotaPolicy,
  ): StorageQuotaStatus {
    const bundlesBytes = (manifest?.bundles ?? []).reduce((acc, b) => acc + b.sizeBytes, 0);
    const blobsBytes = Object.values(manifest?.blobs ?? {}).reduce(
      (acc, b) => acc + getManifestBlobStoredBytes(b),
      0,
    );
    const totalUsedBytes = bundlesBytes + blobsBytes + Math.max(0, manifestBytes);
    return computeStorageQuotaStatus({
      totalUsedBytes,
      policy,
      transportKind: this.kind,
      url: this.url,
    });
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

  async readManifestWithEtag(): Promise<{
    manifest: BundleManifest;
    etag?: string;
    rawBytes: number;
  } | null> {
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
      rawBytes: res.bytes.byteLength,
    };
  }

  async readManifest(): Promise<BundleManifest | null> {
    const res = await this.readManifestWithEtag();
    return res?.manifest ?? null;
  }

  async measureQuota(
    repo: HumaRepository = this.repo,
    options?: MeasureQuotaOptions,
  ): Promise<RemoteQuotaReport> {
    repo.ensureInitialized();
    const readRes = await this.readManifestWithEtag();
    const policy = this.getResolvedQuotaPolicy(options?.policyOverride);
    return computeRemoteQuotaFromManifest({
      repo,
      remoteName: this.remoteName,
      transportKind: this.kind,
      url: this.url,
      manifest: readRes?.manifest ?? null,
      manifestBytes: readRes?.rawBytes ?? 0,
      policy,
      concurrency: options?.concurrency ?? this.concurrency,
    });
  }

  private async createCompactedBundleForRefs(
    resolvableRefs: Array<[string, BundleManifestRef]>,
  ): Promise<Uint8Array> {
    const tmpRoot = await mkdtemp(join(tmpdir(), "huma-compact-"));
    const tmpGitDir = join(tmpRoot, "repo.git");
    const outBundlePath = join(tmpRoot, "compact.bundle");
    try {
      const gitDirRes = await this.repo.git.exec(["rev-parse", "--git-dir"]);
      const objectsDir = resolve(this.repo.paths.repoDir, gitDirRes.stdout.trim(), "objects");
      const gitEnv = {
        ...process.env,
        GIT_TERMINAL_PROMPT: "0",
        LC_ALL: "C",
        GIT_ALTERNATE_OBJECT_DIRECTORIES: objectsDir,
      };

      const runGit = async (args: string[]) => {
        const proc = Bun.spawn(["git", ...args], {
          stdout: "pipe",
          stderr: "pipe",
          env: gitEnv,
        });
        const [stdout, stderr, exitCode] = await Promise.all([
          new Response(proc.stdout).text(),
          new Response(proc.stderr).text(),
          proc.exited,
        ]);
        if (exitCode !== 0) {
          throw new Error(`git ${args.join(" ")} failed: ${stderr.trim() || stdout.trim()}`);
        }
        return stdout;
      };

      await runGit(["init", "--bare", tmpGitDir]);
      const alternatesDir = join(tmpGitDir, "objects", "info");
      await mkdir(alternatesDir, { recursive: true });
      await writeFile(
        join(alternatesDir, "alternates"),
        `${objectsDir.replace(/\\/g, "/")}\n`,
        "utf-8",
      );

      const refNames: string[] = [];
      for (const [refName, entry] of resolvableRefs) {
        await runGit(["--git-dir", tmpGitDir, "update-ref", refName, entry.commitSha]);
        refNames.push(refName);
      }
      await runGit(["--git-dir", tmpGitDir, "bundle", "create", outBundlePath, ...refNames]);
      return new Uint8Array(await readFile(outBundlePath));
    } finally {
      await rm(tmpRoot, { recursive: true, force: true });
    }
  }

  async rotateStorage(options?: RemoteRotateOptions): Promise<RemoteRotateResult> {
    this.repo.ensureInitialized();
    const dryRun = options?.dryRun === true;
    const config = this.repo.loadConfig();
    const policy = this.getResolvedQuotaPolicy();
    const concurrency = resolveSyncConcurrency(options?.concurrency ?? this.concurrency);

    const compactBundles = options?.compactBundles ?? policy.rotate.compactBundles;
    const keepRecentBundles = options?.keepRecentBundles ?? policy.rotate.keepRecentBundles;
    const pruneOrphanBlobs = options?.pruneOrphanBlobs ?? policy.rotate.pruneOrphanBlobs;
    const evictOldestBlobs = options?.evictOldestBlobs ?? policy.rotate.evictOldestBlobs;
    const maxAgeDays = options?.maxAgeDays ?? policy.rotate.maxAgeDays;
    const targetPercent = options?.targetPercent ?? policy.rotate.targetPercent;
    const effectiveMaxBytes = options?.maxBytes ?? policy.maxBytes;

    const targetBytes =
      options?.targetBytes !== undefined
        ? Math.max(0, Math.floor(options.targetBytes))
        : effectiveMaxBytes !== null
          ? Math.floor((effectiveMaxBytes * targetPercent) / 100)
          : null;

    const effectivePolicy: ResolvedRemoteQuotaPolicy = {
      ...policy,
      maxBytes: effectiveMaxBytes,
      rotate: {
        ...policy.rotate,
        compactBundles,
        keepRecentBundles,
        pruneOrphanBlobs,
        evictOldestBlobs,
        ...(maxAgeDays !== undefined ? { maxAgeDays } : {}),
        targetPercent,
      },
    };

    const secret = this.resolveActiveSecret({
      passphrase: options?.passphrase,
      encryptionPassphrase: options?.encryptionPassphrase,
      encryptionKey: options?.encryptionKey,
    });

    const buildEmptyResult = async (): Promise<RemoteRotateResult> => {
      const emptyQuota = await computeRemoteQuotaFromManifest({
        repo: this.repo,
        remoteName: this.remoteName,
        transportKind: this.kind,
        url: this.url,
        manifest: null,
        manifestBytes: 0,
        policy: effectivePolicy,
        concurrency,
      });
      return {
        remoteName: this.remoteName,
        remoteUrl: this.url,
        kind: this.kind,
        supported: true,
        dryRun,
        beforeBytes: 0,
        afterBytes: 0,
        freedBytes: 0,
        bundlesRemoved: 0,
        bundlesFreedBytes: 0,
        orphanBlobsRemoved: 0,
        orphanBlobsFreedBytes: 0,
        evictedBlobsRemoved: 0,
        evictedBlobsFreedBytes: 0,
        skippedUnfetchedRefs: [],
        quotaAfter: emptyQuota,
      };
    };

    interface RotationPlan {
      anyChanged: boolean;
      compactedBundleKey?: string;
      wireCompactedBytes: Uint8Array | null;
      nextManifest: BundleManifest | null;
      nextManifestBytes: Uint8Array | null;
      bundleKeysToDelete: string[];
      blobKeysToDelete: string[];
      result: RemoteRotateResult;
    }

    const planRotation = async (readRes: {
      manifest: BundleManifest;
      etag?: string;
      rawBytes: number;
    }): Promise<RotationPlan> => {
      const { manifest, rawBytes: manifestRawBytes } = readRes;
      if (!dryRun) {
        this.validateManifestEncryption(manifest, secret);
      } else if (manifest.encrypted && secret !== null) {
        this.validateManifestEncryption(manifest, secret);
      }

      const quotaBefore = await computeRemoteQuotaFromManifest({
        repo: this.repo,
        remoteName: this.remoteName,
        transportKind: this.kind,
        url: this.url,
        manifest,
        manifestBytes: manifestRawBytes,
        policy: effectivePolicy,
        concurrency,
      });
      const beforeBytes = quotaBefore.totalUsedBytes;

      const inspection = await inspectManifestRefs(this.repo, manifest);
      const skippedUnfetchedRefs = [...inspection.unfetchedRefs];

      const now = new Date().toISOString();
      const nowMs = Date.now();
      const nextRefs: Record<string, BundleManifestRef> = { ...manifest.refs };
      let nextBundles: BundleManifestEntry[] = [...manifest.bundles];
      const nextBlobs: Record<string, BundleManifestBlob> = { ...manifest.blobs };

      const bundleKeysToDelete: string[] = [];
      const blobKeysToDelete: string[] = [];

      // ------------------------------------------------------------------
      // Stage 1: Compact & prune superseded bundles (zero data loss)
      // Strictly commit-before-delete: plan changes & prepare compacted
      // bundle bytes first; never delete live bundles until manifest commits.
      // ------------------------------------------------------------------
      let compactedBundleKey: string | undefined;
      let wireCompactedBytes: Uint8Array | null = null;
      let bundlesRemoved = 0;
      let bundlesFreedBytes = 0;
      let stage1Changed = false;

      const directActiveKeys = new Set(Object.values(nextRefs).map((r) => r.bundleKey));
      const compactableBundles = nextBundles.filter(
        (b) => !inspection.pinnedBundleKeys.has(b.key),
      );

      if (
        compactBundles &&
        inspection.resolvableRefs.length > 0 &&
        compactableBundles.length > keepRecentBundles
      ) {
        const defaultBranchRef = `refs/heads/${manifest.defaultBranch}`;
        const compactedHeadSha =
          inspection.resolvableRefs.find(([refName]) => refName === defaultBranchRef)?.[1]
            .commitSha ?? inspection.resolvableRefs[0]![1].commitSha;
        const compactId = `compact-${compactedHeadSha.slice(0, 12)}-${shortHash(`${now}:${manifest.generation}:${Math.random()}`, 6)}`;
        const candidateBundleKey = `bundles/${compactId}.bundle`;

        let wireCompactedSize: number;

        if (!dryRun || !manifest.encrypted || secret !== null) {
          const rawCompacted = await this.createCompactedBundleForRefs(inspection.resolvableRefs);
          wireCompactedBytes = await encodeStorageObjectAsync(rawCompacted, {
            compress: this.compress,
            secret: manifest.encrypted ? secret : null,
          });
          wireCompactedSize = wireCompactedBytes.byteLength;
        } else {
          // Encrypted dry-run without passphrase: estimate compacted size from active compactable bundles
          const activeCompactableBytes = compactableBundles
            .filter((b) => directActiveKeys.has(b.key))
            .reduce((acc, b) => acc + b.sizeBytes, 0);
          wireCompactedSize = activeCompactableBytes;
        }

        for (const [refName, entry] of inspection.resolvableRefs) {
          nextRefs[refName] = {
            ...entry,
            bundleKey: candidateBundleKey,
            updatedAt: now,
          };
        }

        const compactedEntry: BundleManifestEntry = {
          key: candidateBundleKey,
          baseSha: null,
          headSha: compactedHeadSha,
          refs: inspection.resolvableRefs.map(([refName]) => refName),
          createdAt: now,
          deviceId: config.deviceId,
          sizeBytes: wireCompactedSize,
        };

        let removedOldBundleBytes = 0;
        for (const oldBundle of compactableBundles) {
          bundleKeysToDelete.push(oldBundle.key);
          bundlesRemoved += 1;
          removedOldBundleBytes += oldBundle.sizeBytes;
        }

        nextBundles = [
          ...nextBundles.filter((b) => inspection.pinnedBundleKeys.has(b.key)),
          compactedEntry,
        ];
        compactedBundleKey = candidateBundleKey;
        bundlesFreedBytes = Math.max(0, removedOldBundleBytes - wireCompactedSize);
        stage1Changed = true;
      } else {
        // At/below keepRecentBundles threshold (or compaction disabled): prune ONLY truly
        // unreferenced dead bundles not needed by ANY active incremental ref chain.
        const allRequiredKeys = collectRequiredBundleKeys(manifest, Object.keys(nextRefs));
        const deadBundles = nextBundles.filter(
          (b) => !allRequiredKeys.has(b.key) && !inspection.pinnedBundleKeys.has(b.key),
        );
        if (deadBundles.length > 0) {
          const deadKeySet = new Set<string>();
          for (const dead of deadBundles) {
            deadKeySet.add(dead.key);
            bundleKeysToDelete.push(dead.key);
            bundlesRemoved += 1;
            bundlesFreedBytes += dead.sizeBytes;
          }
          nextBundles = nextBundles.filter((b) => !deadKeySet.has(b.key));
          stage1Changed = true;
        }
      }

      // ------------------------------------------------------------------
      // Stage 2: Prune orphan / unreferenced blobs (only when all refs are local)
      // ------------------------------------------------------------------
      let orphanBlobsRemoved = 0;
      let orphanBlobsFreedBytes = 0;
      let stage2Changed = false;

      if (pruneOrphanBlobs && skippedUnfetchedRefs.length === 0) {
        const activeCommitShas = Object.values(nextRefs).map((r) => r.commitSha);
        const referencedShas = await collectReferencedBlobShas(
          this.repo,
          activeCommitShas,
          concurrency,
        );
        if (options?.protectOrphanBlobShas) {
          for (const sha of options.protectOrphanBlobShas) {
            referencedShas.add(sha);
          }
        }

        const orphanAgeCutoffMs =
          maxAgeDays !== undefined ? nowMs - maxAgeDays * 86_400_000 : null;
        const orphanCandidates: Array<[string, BundleManifestBlob]> = [];
        for (const [sha, blob] of Object.entries(nextBlobs)) {
          if (referencedShas.has(sha)) {
            continue;
          }
          if (orphanAgeCutoffMs !== null) {
            const uploadedMs = Date.parse(blob.uploadedAt);
            if (Number.isNaN(uploadedMs) || uploadedMs > orphanAgeCutoffMs) {
              continue;
            }
          }
          orphanCandidates.push([sha, blob]);
        }

        for (const [sha, blob] of orphanCandidates) {
          delete nextBlobs[sha];
          blobKeysToDelete.push(this.blobStore.getBlobKey(sha));
          orphanBlobsRemoved += 1;
          orphanBlobsFreedBytes += getManifestBlobStoredBytes(blob);
          stage2Changed = true;
        }
      }

      // ------------------------------------------------------------------
      // Stage 3: Optional FIFO oldest-blob eviction (opt-in only)
      // ------------------------------------------------------------------
      let evictedBlobsRemoved = 0;
      let evictedBlobsFreedBytes = 0;
      let stage3Changed = false;

      const estimateManifestSize = (): number => {
        const draft = {
          ...manifest,
          generation: manifest.generation + 1,
          updatedAt: now,
          updatedBy: config.deviceId,
          refs: nextRefs,
          bundles: nextBundles,
          blobs: nextBlobs,
        };
        return new TextEncoder().encode(`${JSON.stringify(draft, null, 2)}\n`).byteLength;
      };

      const computeCurrentTotalBytes = (): number => {
        const bundlesTotal = nextBundles.reduce((acc, b) => acc + b.sizeBytes, 0);
        const blobsTotal = Object.values(nextBlobs).reduce(
          (acc, b) => acc + getManifestBlobStoredBytes(b),
          0,
        );
        return bundlesTotal + blobsTotal + estimateManifestSize();
      };

      let currentTotalBytes = computeCurrentTotalBytes();
      const shouldRunStage3 =
        evictOldestBlobs === true &&
        ((targetBytes !== null && currentTotalBytes > targetBytes) || maxAgeDays !== undefined);

      if (shouldRunStage3) {
        const evictAgeCutoffMs =
          maxAgeDays !== undefined ? nowMs - maxAgeDays * 86_400_000 : null;
        const sortedBlobs = Object.entries(nextBlobs).sort(([shaA, a], [shaB, b]) => {
          const msA = Date.parse(a.uploadedAt);
          const msB = Date.parse(b.uploadedAt);
          const normA = Number.isNaN(msA) ? Number.POSITIVE_INFINITY : msA;
          const normB = Number.isNaN(msB) ? Number.POSITIVE_INFINITY : msB;
          if (normA !== normB) {
            return normA - normB; // Oldest first
          }
          const sizeDiff = getManifestBlobStoredBytes(b) - getManifestBlobStoredBytes(a);
          if (sizeDiff !== 0) {
            return sizeDiff; // Tie-break: largest first
          }
          return shaA.localeCompare(shaB);
        });

        for (const [sha, blob] of sortedBlobs) {
          const needsQuotaEviction = targetBytes !== null && currentTotalBytes > targetBytes;
          const uploadedMs = Date.parse(blob.uploadedAt);
          const expiredByAge =
            evictAgeCutoffMs !== null &&
            !Number.isNaN(uploadedMs) &&
            uploadedMs <= evictAgeCutoffMs;

          if (!needsQuotaEviction && !expiredByAge) {
            break;
          }

          const storedSize = getManifestBlobStoredBytes(blob);
          delete nextBlobs[sha];
          blobKeysToDelete.push(this.blobStore.getBlobKey(sha));
          evictedBlobsRemoved += 1;
          evictedBlobsFreedBytes += storedSize;
          stage3Changed = true;
          currentTotalBytes = computeCurrentTotalBytes();
        }
      }

      const anyChanged = stage1Changed || stage2Changed || stage3Changed;
      let quotaAfter = quotaBefore;
      let nextManifest: BundleManifest | null = null;
      let nextManifestBytes: Uint8Array | null = null;

      if (anyChanged) {
        nextManifest = BundleManifestSchema.parse({
          ...manifest,
          generation: manifest.generation + 1,
          updatedAt: now,
          updatedBy: config.deviceId,
          refs: nextRefs,
          bundles: nextBundles,
          blobs: nextBlobs,
        });
        nextManifestBytes = new TextEncoder().encode(`${JSON.stringify(nextManifest, null, 2)}\n`);

        quotaAfter = await computeRemoteQuotaFromManifest({
          repo: this.repo,
          remoteName: this.remoteName,
          transportKind: this.kind,
          url: this.url,
          manifest: nextManifest,
          manifestBytes: nextManifestBytes.byteLength,
          policy: effectivePolicy,
          concurrency,
        });
      }

      const afterBytes = quotaAfter.totalUsedBytes;
      const freedBytes = Math.max(0, beforeBytes - afterBytes);

      return {
        anyChanged,
        compactedBundleKey,
        wireCompactedBytes,
        nextManifest,
        nextManifestBytes,
        bundleKeysToDelete,
        blobKeysToDelete,
        result: {
          remoteName: this.remoteName,
          remoteUrl: this.url,
          kind: this.kind,
          supported: true,
          dryRun,
          beforeBytes,
          afterBytes,
          freedBytes,
          ...(compactedBundleKey ? { compactedBundleKey } : {}),
          bundlesRemoved,
          bundlesFreedBytes,
          orphanBlobsRemoved,
          orphanBlobsFreedBytes,
          evictedBlobsRemoved,
          evictedBlobsFreedBytes,
          skippedUnfetchedRefs,
          quotaAfter,
        },
      };
    };

    if (dryRun) {
      const readRes = await this.readManifestWithEtag();
      if (!readRes) {
        return buildEmptyResult();
      }
      return (await planRotation(readRes)).result;
    }

    const deleteSupersededObjects = async (keys: string[]): Promise<void> => {
      if (keys.length === 0) return;
      await runWithConcurrency(keys, concurrency, async (key) => {
        await safeDeleteRemoteObjectWithRetry(this.store, key, 3);
      });
    };

    // Crash-safe Commit-Before-Delete rotation loop:
    // Upload compacted bundle -> verify ETag / manifest.generation CAS -> commit manifest.json
    // -> release lock (if acquired) -> delete superseded bundles & removed blobs (with retries).
    for (let attempt = 0; attempt <= this.maxLockRetries; attempt += 1) {
      // Path A: Native HTTP ETag / If-Match atomic conditional write (no lock-file overhead)
      if (this.store.supportsConditionalWrite) {
        const readRes = await this.readManifestWithEtag();
        if (!readRes) {
          return buildEmptyResult();
        }

        if (readRes.etag) {
          const plan = await planRotation(readRes);
          if (!plan.anyChanged || !plan.nextManifest || !plan.nextManifestBytes) {
            return plan.result;
          }

          let uploadedCompactedKey: string | undefined;
          if (plan.compactedBundleKey && plan.wireCompactedBytes) {
            await this.store.write(plan.compactedBundleKey, plan.wireCompactedBytes, {
              contentType: "application/octet-stream",
            });
            uploadedCompactedKey = plan.compactedBundleKey;
          }

          try {
            await this.store.write(MANIFEST_KEY, plan.nextManifestBytes, {
              contentType: "application/json",
              ifMatch: readRes.etag,
            });
          } catch (err) {
            if (uploadedCompactedKey) {
              await safeDeleteRemoteObject(this.store, uploadedCompactedKey);
            }
            if (err instanceof PreconditionFailedError) {
              if (attempt === this.maxLockRetries) {
                throw new OptimisticLockConflictError(
                  `Concurrent ETag conflict on "${this.remoteName}" during rotation after ${this.maxLockRetries + 1} attempts.`,
                  readRes.manifest.generation,
                  readRes.manifest.generation + 1,
                );
              }
              continue;
            }
            throw err;
          }

          this.blobStore.clearKnownPresent();
          this.blobStore.seedKnownPresent(Object.keys(plan.nextManifest.blobs));

          await deleteSupersededObjects([...plan.bundleKeysToDelete, ...plan.blobKeysToDelete]);
          return plan.result;
        }
      }

      // Path B: Advisory lease lock + manifest.generation CAS
      // Lock is released strictly BEFORE post-commit deletions so slow DELETE batches
      // never expire the lease or block concurrent writers.
      let postCommitDeleteKeys: string[] | null = null;
      let committedResult: RemoteRotateResult | null = null;
      let retryConflict = false;

      const lock = await this.acquireAdvisoryLock(config.deviceId);
      try {
        const readRes = await this.readManifestWithEtag();
        if (!readRes) {
          return buildEmptyResult();
        }

        const plan = await planRotation(readRes);
        if (!plan.anyChanged || !plan.nextManifest || !plan.nextManifestBytes) {
          return plan.result;
        }

        let uploadedCompactedKey: string | undefined;
        if (plan.compactedBundleKey && plan.wireCompactedBytes) {
          await this.store.write(plan.compactedBundleKey, plan.wireCompactedBytes, {
            contentType: "application/octet-stream",
          });
          uploadedCompactedKey = plan.compactedBundleKey;
        }

        // Re-verify manifest.generation before committing to prevent lock-expiry clobber
        const latestManifest = await this.readManifest();
        const latestGeneration = latestManifest?.generation ?? 0;
        if (latestGeneration !== readRes.manifest.generation) {
          if (uploadedCompactedKey) {
            await safeDeleteRemoteObject(this.store, uploadedCompactedKey);
          }
          if (attempt === this.maxLockRetries) {
            throw new OptimisticLockConflictError(
              `Concurrent update detected on "${this.remoteName}" during rotation (expected generation ${readRes.manifest.generation}, found ${latestGeneration}).`,
              readRes.manifest.generation,
              latestGeneration,
            );
          }
          retryConflict = true;
        } else {
          try {
            await this.store.write(MANIFEST_KEY, plan.nextManifestBytes, {
              contentType: "application/json",
              ...(this.store.supportsConditionalWrite && readRes.etag
                ? { ifMatch: readRes.etag }
                : {}),
            });
          } catch (err) {
            if (uploadedCompactedKey) {
              await safeDeleteRemoteObject(this.store, uploadedCompactedKey);
            }
            if (err instanceof PreconditionFailedError) {
              if (attempt === this.maxLockRetries) {
                throw new OptimisticLockConflictError(
                  `Concurrent ETag conflict on "${this.remoteName}" during rotation after ${this.maxLockRetries + 1} attempts.`,
                  readRes.manifest.generation,
                  readRes.manifest.generation + 1,
                );
              }
              retryConflict = true;
            } else {
              throw err;
            }
          }

          if (!retryConflict) {
            this.blobStore.clearKnownPresent();
            this.blobStore.seedKnownPresent(Object.keys(plan.nextManifest.blobs));
            postCommitDeleteKeys = [...plan.bundleKeysToDelete, ...plan.blobKeysToDelete];
            committedResult = plan.result;
          }
        }
      } finally {
        await this.releaseAdvisoryLock(lock);
      }

      if (retryConflict) {
        continue;
      }

      if (postCommitDeleteKeys) {
        await deleteSupersededObjects(postCommitDeleteKeys);
      }
      return committedResult!;
    }

    throw new OptimisticLockConflictError(
      `Rotation on "${this.remoteName}" failed after ${this.maxLockRetries + 1} optimistic lock retries.`,
      -1,
      -1,
    );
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
      const policy = this.getResolvedQuotaPolicy();
      const branch =
        options?.branch ?? (await this.repo.git.getCurrentBranch()) ?? config.defaultBranch;
      const localCommit = await this.repo.git.resolveRef(`refs/heads/${branch}`);
      if (!localCommit) {
        throw new Error(`Local branch "${branch}" does not exist.`);
      }

      const secret = this.resolveActiveSecret(options);

      // Check remote manifest encryption state AND seed blob index BEFORE inspecting or uploading any blobs:
      // 1. Ensures an unconfigured client never leaks plaintext blobs into an encrypted remote bucket.
      // 2. Seeds `ObjectBlobStore.knownPresent` from `manifest.blobs` so already-uploaded blobs
      //    take ZERO remote `exists()` / `get` calls!
      const initialRead = await this.readManifestWithEtag();
      this.validateManifestEncryption(initialRead?.manifest ?? null, secret);
      if (initialRead?.manifest?.blobs) {
        this.blobStore.seedKnownPresent(Object.keys(initialRead.manifest.blobs));
      }

      // Inspect blobs referenced by localCommit WITHOUT uploading yet so quota policies
      // can block or rotate BEFORE writing any object to the remote bucket.
      const localBlobPointers = await collectBlobPointersAtRef(this.repo, localCommit, {
        concurrency,
      });
      const localBlobPointerShas = new Set(localBlobPointers.map((p) => p.pointer.sha256));

      let blobsSkippedExisting = 0;
      let confirmedExistingBlobs: ConfirmedBlobRecord[] = [];
      const missingLocal: string[] = [];
      const pendingBlobSpecs: Array<{ sha256: string; localAbs: string }> = [];

      await runWithConcurrency(localBlobPointers, concurrency, async ({ pointer }) => {
        const existsRemote = await this.blobStore.has(pointer.sha256);
        if (existsRemote) {
          blobsSkippedExisting += 1;
          confirmedExistingBlobs.push({
            sha256: pointer.sha256,
            sizeBytes: pointer.sizeBytes,
          });
          return;
        }
        const localAbs = getBlobCacheAbsPath(this.repo.paths, pointer.sha256);
        if (!existsSync(localAbs)) {
          missingLocal.push(pointer.sha256);
          return;
        }
        pendingBlobSpecs.push({ sha256: pointer.sha256, localAbs });
      });

      interface PreparedBlob {
        sha256: string;
        rawBytes: number;
        encoded: Uint8Array;
      }

      let preparedBlobs: PreparedBlob[] | null = null;
      const ensurePendingBlobsEncoded = async (): Promise<PreparedBlob[]> => {
        if (preparedBlobs !== null) {
          return preparedBlobs;
        }
        preparedBlobs = await runWithConcurrency(
          pendingBlobSpecs,
          concurrency,
          async ({ sha256, localAbs }) => {
            const raw = new Uint8Array(await readFile(localAbs));
            const encoded = await this.blobStore.encodeBlob(raw);
            return { sha256, rawBytes: raw.byteLength, encoded };
          },
        );
        return preparedBlobs;
      };

      let blobsAlreadyUploaded = false;
      let blobsUploaded = 0;
      let rawBytesUploaded = 0;
      let wireBytesUploaded = 0;
      const uploadedBlobs: UploadedBlobRecord[] = [];

      const pacingDelayMs = options?.pacingDelayMs ?? this.pacingDelayMs ?? 0;

      const uploadPendingBlobsOnce = async (): Promise<void> => {
        if (blobsAlreadyUploaded) {
          return;
        }
        const encodedList = await ensurePendingBlobsEncoded();
        if (encodedList.length > 0) {
          await runWithConcurrency(
            encodedList,
            concurrency,
            async (item) => {
              await this.blobStore.putEncoded(item.sha256, item.encoded);
              blobsUploaded += 1;
              rawBytesUploaded += item.rawBytes;
              wireBytesUploaded += item.encoded.byteLength;
              uploadedBlobs.push({
                sha256: item.sha256,
                sizeBytes: item.rawBytes,
                wireBytes: item.encoded.byteLength,
                uploadedAt: new Date().toISOString(),
              });
            },
            { pacingDelayMs },
          );
        }
        blobsAlreadyUploaded = true;
      };

      const buildBlobMetrics = () => ({
        blobsUploaded,
        blobsSkippedExisting,
        ...(missingLocal.length > 0 ? { missingLocalBlobs: missingLocal } : {}),
        rawBytesUploaded,
        wireBytesUploaded,
      });

      let quotaWarning: string | undefined;
      let rotationSummary: StorageSyncRotationSummary | undefined;

      const enforceQuotaBeforeUpload = async (
        currentManifest: BundleManifest | null,
        currentManifestRawBytes: number,
        currentEtag: string | undefined,
        pendingBundleWireBytes: number,
        pendingBlobsWireBytes: number,
      ): Promise<{
        manifest: BundleManifest | null;
        manifestRawBytes: number;
        etag: string | undefined;
        rotated: boolean;
      }> => {
        const pendingWireBytes = pendingBundleWireBytes + pendingBlobsWireBytes;
        if (policy.maxBytes === null || pendingWireBytes <= 0) {
          return {
            manifest: currentManifest,
            manifestRawBytes: currentManifestRawBytes,
            etag: currentEtag,
            rotated: false,
          };
        }

        const currentQuota = await computeRemoteQuotaFromManifest({
          repo: this.repo,
          remoteName: this.remoteName,
          transportKind: this.kind,
          url: this.url,
          manifest: currentManifest,
          manifestBytes: currentManifestRawBytes,
          policy,
          concurrency,
        });
        const projectedBytes = currentQuota.totalUsedBytes + pendingWireBytes;

        if (projectedBytes <= policy.maxBytes) {
          return {
            manifest: currentManifest,
            manifestRawBytes: currentManifestRawBytes,
            etag: currentEtag,
            rotated: false,
          };
        }

        if (policy.onExceed === "block") {
          throw new StorageQuotaExceededError({
            remoteName: this.remoteName,
            usedBytes: currentQuota.totalUsedBytes,
            projectedBytes,
            maxBytes: policy.maxBytes,
            reclaimableBytes: currentQuota.reclaimableBytes,
          });
        }

        if (policy.onExceed === "warn") {
          quotaWarning = `Remote "${this.remoteName}" projected usage (${formatQuotaBytes(projectedBytes)}) exceeds configured cap (${formatQuotaBytes(policy.maxBytes)}).`;
          return {
            manifest: currentManifest,
            manifestRawBytes: currentManifestRawBytes,
            etag: currentEtag,
            rotated: false,
          };
        }

        // policy.onExceed === "rotate"
        const maxAllowedAfterRotate = Math.max(0, policy.maxBytes - pendingWireBytes);
        const policyTarget = Math.floor((policy.maxBytes * policy.rotate.targetPercent) / 100);
        const targetBytes = Math.min(maxAllowedAfterRotate, policyTarget);

        const rot = await this.rotateStorage({
          dryRun: false,
          maxBytes: policy.maxBytes,
          targetBytes,
          protectOrphanBlobShas: localBlobPointerShas,
          concurrency,
          passphrase: options?.passphrase,
          encryptionPassphrase: options?.encryptionPassphrase,
          encryptionKey: options?.encryptionKey,
        });

        const afterRead = await this.readManifestWithEtag();
        const postRotateBytes = rot.afterBytes;
        const projectedAfterRotate = postRotateBytes + pendingWireBytes;

        if (projectedAfterRotate > policy.maxBytes) {
          throw new StorageQuotaExceededError({
            remoteName: this.remoteName,
            usedBytes: postRotateBytes,
            projectedBytes: projectedAfterRotate,
            maxBytes: policy.maxBytes,
            reclaimableBytes: rot.quotaAfter.reclaimableBytes,
            hint: `Auto-rotation freed ${formatQuotaBytes(rot.freedBytes)} but ${formatQuotaBytes(projectedAfterRotate)} still exceeds cap ${formatQuotaBytes(policy.maxBytes)}. Enable --evict-oldest-blobs or raise the quota cap with "huma remote quota set ${this.remoteName}".`,
          });
        }

        rotationSummary = {
          beforeBytes: rot.beforeBytes,
          afterBytes: rot.afterBytes,
          freedBytes: rot.freedBytes,
          ...(rot.compactedBundleKey ? { compactedBundleKey: rot.compactedBundleKey } : {}),
          bundlesRemoved: rot.bundlesRemoved,
          bundlesFreedBytes: rot.bundlesFreedBytes,
          orphanBlobsRemoved: rot.orphanBlobsRemoved,
          orphanBlobsFreedBytes: rot.orphanBlobsFreedBytes,
          evictedBlobsRemoved: rot.evictedBlobsRemoved,
          evictedBlobsFreedBytes: rot.evictedBlobsFreedBytes,
          skippedUnfetchedRefs: rot.skippedUnfetchedRefs,
        };

        // Exclude any blobs intentionally removed by rotation (e.g. Stage 3 FIFO eviction)
        // so we do not re-insert their stale index entries into manifest.blobs.
        const survivingBlobs = afterRead?.manifest?.blobs ?? {};
        confirmedExistingBlobs = confirmedExistingBlobs.filter(
          (entry) => survivingBlobs[entry.sha256] !== undefined,
        );

        return {
          manifest: afterRead?.manifest ?? null,
          manifestRawBytes: afterRead?.rawBytes ?? 0,
          etag: afterRead?.etag,
          rotated: true,
        };
      };

      for (let attempt = 0; attempt <= this.maxLockRetries; attempt += 1) {
        const readRes = attempt === 0 ? initialRead : await this.readManifestWithEtag();
        let manifest = readRes?.manifest ?? null;
        let manifestRawBytes = readRes?.rawBytes ?? 0;
        let expectedEtag = readRes?.etag;
        let expectedGeneration = manifest?.generation ?? 0;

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
          if (!blobsAlreadyUploaded && pendingBlobSpecs.length > 0) {
            const encodedPending = await ensurePendingBlobsEncoded();
            const pendingBlobsWireBytes = encodedPending.reduce(
              (acc, b) => acc + b.encoded.byteLength,
              0,
            );
            const enforced = await enforceQuotaBeforeUpload(
              manifest,
              manifestRawBytes,
              expectedEtag,
              0,
              pendingBlobsWireBytes,
            );
            manifest = enforced.manifest;
            manifestRawBytes = enforced.manifestRawBytes;
            expectedEtag = enforced.etag;
            expectedGeneration = manifest?.generation ?? 0;
            await uploadPendingBlobsOnce();
          }

          // P1 #2: Whenever pending blobs were re-uploaded on an up-to-date branch (e.g. after
          // Stage 3 FIFO eviction), commit an updated manifest.json recording them in manifest.blobs
          // so billed storage & quotaStatus stay accurate.
          if (uploadedBlobs.length > 0 && manifest) {
            const buildBlobIndexManifest = (base: BundleManifest): BundleManifest => {
              this.validateManifestEncryption(base, secret);
              const now = new Date().toISOString();
              const nextBlobs: Record<string, BundleManifestBlob> = {
                ...base.blobs,
              };
              for (const uploadedBlob of uploadedBlobs) {
                nextBlobs[uploadedBlob.sha256] = {
                  sizeBytes: uploadedBlob.sizeBytes,
                  wireBytes: uploadedBlob.wireBytes,
                  uploadedAt: uploadedBlob.uploadedAt,
                };
              }
              return BundleManifestSchema.parse({
                ...base,
                generation: base.generation + 1,
                updatedAt: now,
                updatedBy: config.deviceId,
                blobs: nextBlobs,
              });
            };

            const useConditionalBlobCommit =
              Boolean(this.store.supportsConditionalWrite) && Boolean(expectedEtag);
            if (useConditionalBlobCommit) {
              const nextManifest = buildBlobIndexManifest(manifest);
              const manifestBytes = new TextEncoder().encode(
                `${JSON.stringify(nextManifest, null, 2)}\n`,
              );
              try {
                await this.store.write(MANIFEST_KEY, manifestBytes, {
                  contentType: "application/json",
                  ifMatch: expectedEtag,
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
              manifest = nextManifest;
              manifestRawBytes = manifestBytes.byteLength;
              expectedGeneration = nextManifest.generation;
            } else {
              const lock = await this.acquireAdvisoryLock(config.deviceId);
              let retryConflict = false;
              try {
                const latestManifest = await this.readManifest();
                const latestGeneration = latestManifest?.generation ?? 0;
                if (!latestManifest || latestGeneration !== expectedGeneration) {
                  if (attempt === this.maxLockRetries) {
                    throw new OptimisticLockConflictError(
                      `Concurrent update detected on "${this.remoteName}" (expected generation ${expectedGeneration}, found ${latestGeneration}).`,
                      expectedGeneration,
                      latestGeneration,
                    );
                  }
                  retryConflict = true;
                } else {
                  const nextManifest = buildBlobIndexManifest(latestManifest);
                  const manifestBytes = new TextEncoder().encode(
                    `${JSON.stringify(nextManifest, null, 2)}\n`,
                  );
                  await this.store.write(MANIFEST_KEY, manifestBytes, {
                    contentType: "application/json",
                  });
                  manifest = nextManifest;
                  manifestRawBytes = manifestBytes.byteLength;
                  expectedGeneration = nextManifest.generation;
                }
              } finally {
                await this.releaseAdvisoryLock(lock);
              }
              if (retryConflict) {
                continue;
              }
            }
          }

          return {
            remoteName: this.remoteName,
            transportKind: this.kind,
            branch,
            updated: blobsUploaded > 0,
            localCommit,
            remoteCommit,
            diverged: false,
            ...buildBlobMetrics(),
            durationMs: Date.now() - startedAt,
            manifestGeneration: expectedGeneration,
            encrypted: Boolean(secret || manifest?.encrypted),
            quotaStatus: this.buildQuotaStatusFromManifest(manifest, manifestRawBytes, policy),
            ...(quotaWarning ? { quotaWarning } : {}),
            ...(rotationSummary ? { rotation: rotationSummary } : {}),
            message:
              blobsUploaded > 0
                ? `Uploaded ${blobsUploaded} missing blob(s) and updated manifest (gen ${expectedGeneration}).`
                : "Already up to date.",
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
            ...buildBlobMetrics(),
            durationMs: Date.now() - startedAt,
            manifestGeneration: expectedGeneration,
            encrypted: Boolean(secret || manifest?.encrypted),
            quotaStatus: this.buildQuotaStatusFromManifest(manifest, manifestRawBytes, policy),
            ...(quotaWarning ? { quotaWarning } : {}),
            ...(rotationSummary ? { rotation: rotationSummary } : {}),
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
              ...buildBlobMetrics(),
              durationMs: Date.now() - startedAt,
              manifestGeneration: expectedGeneration,
              encrypted: Boolean(secret || manifest?.encrypted),
              quotaStatus: this.buildQuotaStatusFromManifest(manifest, manifestRawBytes, policy),
              ...(quotaWarning ? { quotaWarning } : {}),
              ...(rotationSummary ? { rotation: rotationSummary } : {}),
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

        // Pre-encode pending blobs (once) to obtain exact wire byte size BEFORE any remote writes
        const encodedPending = blobsAlreadyUploaded ? [] : await ensurePendingBlobsEncoded();
        const pendingBlobsWireBytes = blobsAlreadyUploaded
          ? 0
          : encodedPending.reduce((acc, b) => acc + b.encoded.byteLength, 0);

        const enforced = await enforceQuotaBeforeUpload(
          manifest,
          manifestRawBytes,
          expectedEtag,
          wireBundleBytes.byteLength,
          pendingBlobsWireBytes,
        );
        manifest = enforced.manifest;
        manifestRawBytes = enforced.manifestRawBytes;
        expectedEtag = enforced.etag;
        expectedGeneration = manifest?.generation ?? 0;

        // Upload missing content-addressed blobs concurrently (only AFTER quota enforcement passes!)
        await uploadPendingBlobsOnce();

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
          for (const existingBlob of confirmedExistingBlobs) {
            if (!nextBlobs[existingBlob.sha256]) {
              nextBlobs[existingBlob.sha256] = {
                sizeBytes: existingBlob.sizeBytes,
                uploadedAt: now,
              };
            }
          }
          for (const uploadedBlob of uploadedBlobs) {
            nextBlobs[uploadedBlob.sha256] = {
              sizeBytes: uploadedBlob.sizeBytes,
              wireBytes: uploadedBlob.wireBytes,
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
            ...buildBlobMetrics(),
            durationMs: Date.now() - startedAt,
            manifestGeneration: nextManifest.generation,
            encrypted: Boolean(nextManifest.encrypted),
            quotaStatus: this.buildQuotaStatusFromManifest(
              nextManifest,
              manifestBytes.byteLength,
              policy,
            ),
            ...(quotaWarning ? { quotaWarning } : {}),
            ...(rotationSummary ? { rotation: rotationSummary } : {}),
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
          const manifestBytes = new TextEncoder().encode(
            `${JSON.stringify(nextManifest, null, 2)}\n`,
          );
          await this.store.write(MANIFEST_KEY, manifestBytes, {
            contentType: "application/json",
          });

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
            ...buildBlobMetrics(),
            durationMs: Date.now() - startedAt,
            manifestGeneration: nextManifest.generation,
            encrypted: Boolean(nextManifest.encrypted),
            quotaStatus: this.buildQuotaStatusFromManifest(
              nextManifest,
              manifestBytes.byteLength,
              policy,
            ),
            ...(quotaWarning ? { quotaWarning } : {}),
            ...(rotationSummary ? { rotation: rotationSummary } : {}),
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

      const pacingDelayMs = options?.pacingDelayMs ?? this.pacingDelayMs ?? 0;
      const down = await syncBlobsDownForRefs(
        this.repo,
        blobSyncCommitShas,
        this.blobStore,
        { concurrency, pacingDelayMs },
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

      const pacingDelayMs = options?.pacingDelayMs ?? this.pacingDelayMs ?? 0;
      const resolved = (await this.repo.git.resolveRef(ref)) ?? ref;
      const down = await syncBlobsDown(this.repo, resolved, this.blobStore, {
        concurrency,
        pacingDelayMs,
      });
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
