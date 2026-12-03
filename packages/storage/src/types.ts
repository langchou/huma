import type {
  HumaRepository,
  RemoteKind,
  RemoteQuotaOnExceed,
  RemoteQuotaPolicyInput,
  RemoteQuotaPreset,
} from "@huma/core";

export type ParsedRemoteUrl =
  | {
      kind: "cf-r2";
      rawUrl: string;
      sanitizedUrl: string;
      bucket: string;
      prefix: string;
    }
  | {
      kind: "gdrive";
      rawUrl: string;
      sanitizedUrl: string;
      space: "drive" | "appDataFolder";
      folderPath: string;
      rootFolderId?: string;
    }
  | {
      kind: "rclone";
      rawUrl: string;
      sanitizedUrl: string;
      remoteName: string;
      remotePath: string;
    }
  | {
      kind: "webdav";
      rawUrl: string;
      sanitizedUrl: string;
      httpBaseUrl: string;
      username?: string;
      password?: string;
    }
  | {
      kind: "s3";
      provider: "s3" | "r2";
      rawUrl: string;
      sanitizedUrl: string;
      bucket: string;
      prefix: string;
      endpoint?: string;
      region?: string;
      accountId?: string;
    }
  | {
      kind: "git-ssh";
      rawUrl: string;
      sanitizedUrl: string;
    }
  | {
      kind: "git-https";
      rawUrl: string;
      sanitizedUrl: string;
    }
  | {
      kind: "git-local";
      rawUrl: string;
      sanitizedUrl: string;
      localPath: string;
    };

export function parseRemoteUrl(rawUrl: string): ParsedRemoteUrl {
  const trimmed = rawUrl.trim();
  if (trimmed.length === 0) {
    throw new Error("Remote URL cannot be empty.");
  }

  // cf-r2://<bucket>[/<prefix>] (Zero-server Cloudflare R2 via browser OAuth / Wrangler)
  if (trimmed.startsWith("cf-r2://")) {
    const afterScheme = trimmed.slice("cf-r2://".length);
    if (!afterScheme || afterScheme.startsWith("/")) {
      throw new Error(`Invalid cf-r2 URL "${rawUrl}": missing bucket name.`);
    }
    let parsed: URL;
    try {
      parsed = new URL(`https://${afterScheme}`);
    } catch {
      throw new Error(`Invalid cf-r2 URL "${rawUrl}".`);
    }
    const bucket = parsed.hostname.trim();
    if (!bucket) {
      throw new Error(`Invalid cf-r2 URL "${rawUrl}": missing bucket name.`);
    }
    const prefix = parsed.pathname.replace(/^\/+|\/+$/g, "");
    const sanitizedUrl = prefix ? `cf-r2://${bucket}/${prefix}` : `cf-r2://${bucket}`;
    return {
      kind: "cf-r2",
      rawUrl: trimmed,
      sanitizedUrl,
      bucket,
      prefix,
    };
  }

  // gdrive://appDataFolder[/<prefix>]
  // gdrive://folder/<folderId>[/<prefix>]
  // gdrive://<folderName>[/<subpath>]
  if (trimmed.startsWith("gdrive://")) {
    // biome-ignore lint/suspicious/noControlCharactersInRegex: reject control chars in remote URLs
    if (/[\x00-\x1f\x7f]/.test(rawUrl)) {
      throw new Error(`Invalid gdrive URL "${rawUrl}": contains control characters.`);
    }
    const afterScheme = trimmed.slice("gdrive://".length);
    if (!afterScheme || afterScheme.startsWith("/")) {
      throw new Error(`Invalid gdrive URL "${rawUrl}": missing folder name or space.`);
    }
    const withoutTrailingSlashes = afterScheme.replace(/\/+$/, "");
    if (!withoutTrailingSlashes) {
      throw new Error(`Invalid gdrive URL "${rawUrl}": missing folder name or space.`);
    }

    const segments = withoutTrailingSlashes.split("/");
    for (const seg of segments) {
      if (seg.length === 0) {
        throw new Error(`Invalid gdrive URL "${rawUrl}": empty path segment.`);
      }
      let decoded = seg;
      try {
        decoded = decodeURIComponent(seg);
      } catch {
        // Keep raw segment if not valid percent-encoding
      }
      if (
        seg === "." ||
        seg === ".." ||
        decoded === "." ||
        decoded === ".." ||
        decoded.includes("/") ||
        decoded.includes("\\") ||
        // biome-ignore lint/suspicious/noControlCharactersInRegex: reject encoded control chars
        /[\x00-\x1f\x7f]/.test(decoded)
      ) {
        throw new Error(`Invalid gdrive URL "${rawUrl}": invalid or unsafe path segment "${seg}".`);
      }
    }

    const head = segments[0]!;
    if (head === "appDataFolder") {
      const folderPath = segments.slice(1).join("/");
      const sanitizedUrl = folderPath
        ? `gdrive://appDataFolder/${folderPath}`
        : "gdrive://appDataFolder";
      return {
        kind: "gdrive",
        rawUrl: trimmed,
        sanitizedUrl,
        space: "appDataFolder",
        folderPath,
        rootFolderId: undefined,
      };
    }

    if (head === "folder") {
      const folderId = segments[1];
      if (!folderId) {
        throw new Error(`Invalid gdrive URL "${rawUrl}": missing folder ID after gdrive://folder/.`);
      }
      if (!/^[a-zA-Z0-9._-]+$/.test(folderId)) {
        throw new Error(`Invalid gdrive URL "${rawUrl}": invalid Google Drive folder ID "${folderId}".`);
      }
      const folderPath = segments.slice(2).join("/");
      const sanitizedUrl = folderPath
        ? `gdrive://folder/${folderId}/${folderPath}`
        : `gdrive://folder/${folderId}`;
      return {
        kind: "gdrive",
        rawUrl: trimmed,
        sanitizedUrl,
        space: "drive",
        rootFolderId: folderId,
        folderPath,
      };
    }

    const folderPath = segments.join("/");
    const sanitizedUrl = `gdrive://${folderPath}`;
    return {
      kind: "gdrive",
      rawUrl: trimmed,
      sanitizedUrl,
      space: "drive",
      folderPath,
      rootFolderId: undefined,
    };
  }

  // rclone://<remote>[/<path>]
  if (trimmed.startsWith("rclone://")) {
    const rest = trimmed.slice("rclone://".length).replace(/^\/+/, "");
    const slashIdx = rest.indexOf("/");
    const remoteName = (slashIdx === -1 ? rest : rest.slice(0, slashIdx)).replace(/:$/, "");
    const remotePath = slashIdx === -1 ? "" : rest.slice(slashIdx + 1).replace(/^\/+|\/+$/g, "");
    if (!remoteName) {
      throw new Error(`Invalid rclone remote URL "${rawUrl}": missing remote name.`);
    }
    return {
      kind: "rclone",
      rawUrl: trimmed,
      sanitizedUrl: trimmed,
      remoteName,
      remotePath,
    };
  }

  // webdav:// or webdavs://
  if (trimmed.startsWith("webdav://") || trimmed.startsWith("webdavs://")) {
    const isTls = trimmed.startsWith("webdavs://");
    const afterScheme = trimmed.slice(isTls ? "webdavs://".length : "webdav://".length);
    if (!afterScheme || afterScheme.startsWith("/")) {
      throw new Error(`Invalid WebDAV URL "${rawUrl}": missing hostname.`);
    }
    const httpEquivalent = `${isTls ? "https://" : "http://"}${afterScheme}`;
    let parsed: URL;
    try {
      parsed = new URL(httpEquivalent);
    } catch {
      throw new Error(`Invalid WebDAV URL "${rawUrl}".`);
    }
    if (!parsed.hostname) {
      throw new Error(`Invalid WebDAV URL "${rawUrl}": missing hostname.`);
    }

    const username = parsed.username ? decodeURIComponent(parsed.username) : undefined;
    const password = parsed.password ? decodeURIComponent(parsed.password) : undefined;

    const cleanPath = parsed.pathname.replace(/\/+$/, "");
    const portPart = parsed.port ? `:${parsed.port}` : "";
    const hostPart = `${parsed.hostname}${portPart}`;
    const httpBaseUrl = `${isTls ? "https" : "http"}://${hostPart}${cleanPath}`;
    const sanitizedUrl = `${isTls ? "webdavs" : "webdav"}://${hostPart}${cleanPath}`;

    return {
      kind: "webdav",
      rawUrl: trimmed,
      sanitizedUrl,
      httpBaseUrl,
      username,
      password,
    };
  }

  // s3://<bucket>[/<prefix>] or r2://<bucket>[/<prefix>]
  if (trimmed.startsWith("s3://") || trimmed.startsWith("r2://")) {
    const provider: "s3" | "r2" = trimmed.startsWith("r2://") ? "r2" : "s3";
    const afterScheme = trimmed.slice(5);
    if (!afterScheme || afterScheme.startsWith("/")) {
      throw new Error(`Invalid ${provider} URL "${rawUrl}": missing bucket name.`);
    }
    const httpEquivalent = `https://${afterScheme}`;
    let parsed: URL;
    try {
      parsed = new URL(httpEquivalent);
    } catch {
      throw new Error(`Invalid ${provider} URL "${rawUrl}".`);
    }
    const bucket = parsed.hostname.trim();
    if (!bucket) {
      throw new Error(`Invalid ${provider} URL "${rawUrl}": missing bucket name.`);
    }
    const prefix = parsed.pathname.replace(/^\/+|\/+$/g, "");
    const endpoint = parsed.searchParams.get("endpoint") ?? undefined;
    const region = parsed.searchParams.get("region") ?? undefined;
    const accountId = parsed.searchParams.get("accountId") ?? undefined;
    const sanitizedUrl = prefix ? `${provider}://${bucket}/${prefix}` : `${provider}://${bucket}`;

    return {
      kind: "s3",
      provider,
      rawUrl: trimmed,
      sanitizedUrl,
      bucket,
      prefix,
      endpoint,
      region,
      accountId,
    };
  }

  if (trimmed.startsWith("https://") || trimmed.startsWith("http://")) {
    return { kind: "git-https", rawUrl: trimmed, sanitizedUrl: trimmed };
  }

  if (trimmed.startsWith("ssh://") || /^[^@/\s]+@[^:\s]+:.+$/.test(trimmed)) {
    return { kind: "git-ssh", rawUrl: trimmed, sanitizedUrl: trimmed };
  }

  if (trimmed.startsWith("file://")) {
    return {
      kind: "git-local",
      rawUrl: trimmed,
      sanitizedUrl: trimmed,
      localPath: trimmed.slice("file://".length),
    };
  }

  return {
    kind: "git-local",
    rawUrl: trimmed,
    sanitizedUrl: trimmed,
    localPath: trimmed,
  };
}

export class OptimisticLockConflictError extends Error {
  readonly expectedGeneration: number;
  readonly actualGeneration: number;

  constructor(message: string, expectedGeneration: number, actualGeneration: number) {
    super(message);
    this.name = "OptimisticLockConflictError";
    this.expectedGeneration = expectedGeneration;
    this.actualGeneration = actualGeneration;
  }
}

export class PreconditionFailedError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "PreconditionFailedError";
  }
}

export interface StorageQuotaExceededErrorDetails {
  remoteName: string;
  usedBytes: number;
  projectedBytes: number;
  maxBytes: number;
  reclaimableBytes: number;
  hint?: string;
}

export class StorageQuotaExceededError extends Error {
  readonly remoteName: string;
  readonly usedBytes: number;
  readonly projectedBytes: number;
  readonly maxBytes: number;
  readonly reclaimableBytes: number;
  readonly hint: string;

  constructor(details: StorageQuotaExceededErrorDetails, message?: string) {
    const hint =
      details.hint ??
      `Run "huma remote rotate ${details.remoteName}" to reclaim space or update the cap with "huma remote quota set ${details.remoteName}".`;
    const defaultMessage =
      message ??
      `Remote "${details.remoteName}" storage quota exceeded: projected ${details.projectedBytes} B > cap ${details.maxBytes} B (currently ${details.usedBytes} B, reclaimable ${details.reclaimableBytes} B). ${hint}`;
    super(defaultMessage);
    this.name = "StorageQuotaExceededError";
    this.remoteName = details.remoteName;
    this.usedBytes = details.usedBytes;
    this.projectedBytes = details.projectedBytes;
    this.maxBytes = details.maxBytes;
    this.reclaimableBytes = details.reclaimableBytes;
    this.hint = hint;
  }
}

export interface ResolvedRemoteRotatePolicy {
  compactBundles: boolean;
  keepRecentBundles: number;
  pruneOrphanBlobs: boolean;
  evictOldestBlobs: boolean;
  maxAgeDays?: number;
  targetPercent: number;
}

export interface ResolvedRemoteQuotaPolicy {
  preset: RemoteQuotaPreset;
  maxBytes: number | null;
  warnPercent: number;
  onExceed: RemoteQuotaOnExceed;
  rotate: ResolvedRemoteRotatePolicy;
}

export interface CloudflareR2FreeTierStatus {
  provider: "cloudflare-r2";
  storageLimitBytes: number;
  safeRecommendedCapBytes: number;
  classALimitMonthly: number;
  classBLimitMonthly: number;
  usagePercent: number;
}

export interface GoogleDriveFreeTierStatus {
  provider: "google-drive";
  storageLimitBytes: number;
  safeRecommendedCapBytes: number;
  classALimitMonthly?: number;
  classBLimitMonthly?: number;
  usagePercent: number;
}

export type RemoteFreeTierStatus = CloudflareR2FreeTierStatus | GoogleDriveFreeTierStatus;
export type FreeTierStatus = RemoteFreeTierStatus;

export interface RemoteQuotaReport {
  remoteName: string;
  remoteUrl: string;
  kind: RemoteKind;
  supported: boolean;
  reason?: string;
  measuredAt: string;
  manifestGeneration: number;
  totalUsedBytes: number;
  bundlesBytes: number;
  bundleCount: number;
  activeBundlesBytes: number;
  supersededBundlesBytes: number;
  supersededBundleCount: number;
  blobsBytes: number;
  blobCount: number;
  referencedBlobsBytes: number;
  orphanBlobsBytes: number;
  orphanBlobCount: number;
  manifestBytes: number;
  reclaimableBytes: number;
  activeRefCount: number;
  oldestBlobAt: string | null;
  newestBundleAt: string | null;
  freeTier: RemoteFreeTierStatus | null;
  policy: ResolvedRemoteQuotaPolicy;
  capUsagePercent: number | null;
  overWarning: boolean;
  overCap: boolean;
  unfetchedRefs: string[];
}

export interface MeasureQuotaOptions {
  concurrency?: number;
  policyOverride?: RemoteQuotaPolicyInput | null;
}

export interface RemoteRotateOptions {
  dryRun?: boolean;
  compactBundles?: boolean;
  keepRecentBundles?: number;
  pruneOrphanBlobs?: boolean;
  evictOldestBlobs?: boolean;
  maxAgeDays?: number;
  targetPercent?: number;
  maxBytes?: number;
  /** Optional explicit post-rotation byte ceiling (used by pre-upload auto-rotate to ensure upload headroom). */
  targetBytes?: number;
  /** Optional set of blob SHA-256s to protect from orphan pruning during an in-progress push. */
  protectOrphanBlobShas?: Iterable<string>;
  concurrency?: number;
  passphrase?: string;
  encryptionPassphrase?: string;
  encryptionKey?: string | Uint8Array;
}

export interface RemoteRotateResult {
  remoteName: string;
  remoteUrl: string;
  kind: RemoteKind;
  supported: boolean;
  reason?: string;
  dryRun: boolean;
  beforeBytes: number;
  afterBytes: number;
  freedBytes: number;
  compactedBundleKey?: string;
  bundlesRemoved: number;
  bundlesFreedBytes: number;
  orphanBlobsRemoved: number;
  orphanBlobsFreedBytes: number;
  evictedBlobsRemoved: number;
  evictedBlobsFreedBytes: number;
  skippedUnfetchedRefs: string[];
  quotaAfter: RemoteQuotaReport;
}

export interface StorageQuotaStatus {
  usedBytes: number;
  maxBytes: number | null;
  freeTierBytes: number | null;
  overWarning: boolean;
  overCap: boolean;
  usagePercent: number | null;
}

export interface StorageSyncRotationSummary {
  beforeBytes: number;
  afterBytes: number;
  freedBytes: number;
  compactedBundleKey?: string;
  bundlesRemoved: number;
  bundlesFreedBytes: number;
  orphanBlobsRemoved: number;
  orphanBlobsFreedBytes: number;
  evictedBlobsRemoved: number;
  evictedBlobsFreedBytes: number;
  skippedUnfetchedRefs: string[];
}

export interface ObjectReadResult {
  bytes: Uint8Array;
  etag?: string;
}

export interface ObjectWriteOptions {
  ifMatch?: string;
  ifNoneMatch?: string;
  contentType?: string;
}

export interface RemoteObjectStore {
  readonly transportKind: Exclude<RemoteKind, "git">;
  readonly supportsConditionalWrite?: boolean;
  verify(): Promise<{ ok: boolean; message?: string }>;
  read(key: string): Promise<ObjectReadResult | null>;
  write(key: string, bytes: Uint8Array, options?: ObjectWriteOptions): Promise<{ etag?: string }>;
  exists(key: string): Promise<boolean>;
  delete(key: string): Promise<void>;
}

export interface StorageSyncOptions {
  branch?: string;
  force?: boolean;
  autoForkOnDiverge?: boolean;
  /** Automatically 3-way merge diverged local/remote branches and fold remote device/* branches on pull (default `true`). */
  autoMerge?: boolean;
  passphrase?: string;
  encryptionPassphrase?: string;
  encryptionKey?: string | Uint8Array;
  /** Bounded worker-pool concurrency for parallel blob & bundle transfers (default 6 or HUMA_SYNC_CONCURRENCY). */
  concurrency?: number;
  /** Optional gentle sleep (ms) between blob transfers during background daemon syncs (default: 0). */
  pacingDelayMs?: number;
}

export interface StorageSyncResult {
  remoteName: string;
  transportKind: RemoteKind;
  branch: string;
  updated: boolean;
  localCommit: string | null;
  remoteCommit: string | null;
  diverged: boolean;
  merged?: boolean;
  mergedRefs?: string[];
  conflictsAutoResolved?: number;
  deviceBranchCreated?: string;
  blobsUploaded?: number;
  blobsDownloaded?: number;
  blobsSkippedExisting?: number;
  missingLocalBlobs?: string[];
  missingRemoteBlobs?: string[];
  rawBytesUploaded?: number;
  wireBytesUploaded?: number;
  durationMs?: number;
  manifestGeneration?: number;
  encrypted?: boolean;
  quotaStatus?: StorageQuotaStatus;
  quotaWarning?: string;
  rotation?: StorageSyncRotationSummary;
  message?: string;
}

export interface FetchBlobsForRefResult {
  downloaded: number;
  skippedLocal: number;
  missingRemote: string[];
}

export interface StorageTransport {
  readonly kind: RemoteKind;
  readonly remoteName: string;
  readonly url: string;
  verify(): Promise<{ ok: boolean; message?: string }>;
  lsRemote(): Promise<Record<string, string>>;
  push(options?: StorageSyncOptions): Promise<StorageSyncResult>;
  pull(options?: StorageSyncOptions): Promise<StorageSyncResult>;
  /** Optional on-demand blob download for a specific commit/ref (e.g. during checkout of a device/* branch). */
  fetchBlobsForRef?(
    ref: string,
    options?: StorageSyncOptions,
  ): Promise<FetchBlobsForRefResult>;
  /** Optional storage quota & free-tier measurement (supported by object-bundle remotes). */
  measureQuota?(
    repo?: HumaRepository,
    options?: MeasureQuotaOptions,
  ): Promise<RemoteQuotaReport>;
  /** Optional safe 3-stage remote storage rotation (supported by object-bundle remotes). */
  rotateStorage?(options?: RemoteRotateOptions): Promise<RemoteRotateResult>;
}

export interface BlobStore {
  put(sha256: string, content: Uint8Array): Promise<void>;
  get(sha256: string): Promise<Uint8Array | null>;
  has(sha256: string): Promise<boolean>;
  delete(sha256: string): Promise<void>;
  /** Seed known-present blob SHA-256s (e.g. from manifest.json) so redundant remote exists() calls are avoided. */
  seedKnownPresent?(sha256s: Iterable<string>): void;
  /** Upload blob and return raw + wire byte sizes for transfer metrics. */
  putWithMetrics?(
    sha256: string,
    content: Uint8Array,
  ): Promise<{ rawBytes: number; wireBytes: number }>;
}
