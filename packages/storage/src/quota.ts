import {
  CLOUDFLARE_R2_FREE_CLASS_A_OPS,
  CLOUDFLARE_R2_FREE_CLASS_B_OPS,
  CLOUDFLARE_R2_FREE_STORAGE_BYTES,
  CLOUDFLARE_R2_SAFE_CAP_BYTES,
  GOOGLE_DRIVE_FREE_STORAGE_BYTES,
  GOOGLE_DRIVE_SAFE_CAP_BYTES,
  type HumaRepository,
  type RemoteKind,
  type RemoteQuotaPolicy,
  type RemoteQuotaPolicyInput,
  RemoteQuotaPolicySchema,
  RemoteRotatePolicySchema,
} from "@huma/core";
import { collectBlobPointersAtRef, resolveSyncConcurrency } from "./blobs.ts";
import type {
  BundleManifest,
  BundleManifestBlob,
  BundleManifestRef,
} from "./object-bundle-transport.ts";
import type {
  CloudflareR2FreeTierStatus,
  GoogleDriveFreeTierStatus,
  RemoteFreeTierStatus,
  RemoteQuotaReport,
  RemoteRotateResult,
  ResolvedRemoteQuotaPolicy,
  StorageQuotaStatus,
} from "./types.ts";

export function isCloudflareR2Remote(kind: RemoteKind, url: string): boolean {
  if (kind === "cf-r2") {
    return true;
  }
  const lower = url.trim().toLowerCase();
  return lower.startsWith("cf-r2://") || lower.startsWith("r2://");
}

export function isGoogleDriveRemote(
  kind: RemoteKind,
  url: string,
  quotaPolicy?: Pick<RemoteQuotaPolicyInput, "preset"> | null,
): boolean {
  if (kind === "gdrive") {
    return true;
  }
  if (quotaPolicy?.preset === "gdrive-free") {
    return true;
  }
  const lower = url.trim().toLowerCase();
  if (lower.startsWith("gdrive://")) {
    return true;
  }
  return /^rclone:\/\/huma-gdrive(?:[:/]|$)/.test(lower);
}

export function createR2FreeQuotaPolicy(
  overrides?: Partial<RemoteQuotaPolicyInput>,
): RemoteQuotaPolicy {
  const rotateOverrides = overrides?.rotate ?? {};
  const rotate = RemoteRotatePolicySchema.parse({
    compactBundles: true,
    keepRecentBundles: 2,
    pruneOrphanBlobs: true,
    evictOldestBlobs: false,
    targetPercent: 80,
    ...rotateOverrides,
  });

  return RemoteQuotaPolicySchema.parse({
    warnPercent: 80,
    onExceed: "rotate",
    ...overrides,
    preset: overrides?.preset ?? "r2-free",
    maxBytes: overrides?.maxBytes ?? CLOUDFLARE_R2_SAFE_CAP_BYTES,
    rotate,
  });
}

export function createGdriveFreeQuotaPolicy(
  overrides?: Partial<RemoteQuotaPolicyInput>,
): RemoteQuotaPolicy {
  const rotateOverrides = overrides?.rotate ?? {};
  const rotate = RemoteRotatePolicySchema.parse({
    compactBundles: true,
    keepRecentBundles: 2,
    pruneOrphanBlobs: true,
    evictOldestBlobs: false,
    targetPercent: 80,
    ...rotateOverrides,
  });

  return RemoteQuotaPolicySchema.parse({
    warnPercent: 80,
    onExceed: "rotate",
    ...overrides,
    preset: overrides?.preset ?? "gdrive-free",
    maxBytes: overrides?.maxBytes ?? GOOGLE_DRIVE_SAFE_CAP_BYTES,
    rotate,
  });
}

export function resolveRemoteQuotaPolicy(
  rawPolicy?: RemoteQuotaPolicyInput | null,
): ResolvedRemoteQuotaPolicy {
  const parsed = RemoteQuotaPolicySchema.parse(rawPolicy ?? {});
  const rotateParsed = RemoteRotatePolicySchema.parse(parsed.rotate ?? {});

  let preset: ResolvedRemoteQuotaPolicy["preset"];
  let maxBytes: number | null;

  if (parsed.preset === "unlimited") {
    preset = "unlimited";
    maxBytes = null;
  } else if (parsed.preset === "r2-free") {
    preset = "r2-free";
    maxBytes = parsed.maxBytes ?? CLOUDFLARE_R2_SAFE_CAP_BYTES;
  } else if (parsed.preset === "gdrive-free") {
    preset = "gdrive-free";
    maxBytes = parsed.maxBytes ?? GOOGLE_DRIVE_SAFE_CAP_BYTES;
  } else if (parsed.maxBytes !== undefined && parsed.maxBytes !== null) {
    preset = parsed.preset ?? "custom";
    maxBytes = parsed.maxBytes;
  } else {
    preset = parsed.preset ?? "unlimited";
    maxBytes = null;
  }

  return {
    preset,
    maxBytes,
    warnPercent: parsed.warnPercent,
    onExceed: parsed.onExceed,
    rotate: {
      compactBundles: rotateParsed.compactBundles,
      keepRecentBundles: rotateParsed.keepRecentBundles,
      pruneOrphanBlobs: rotateParsed.pruneOrphanBlobs,
      evictOldestBlobs: rotateParsed.evictOldestBlobs,
      ...(rotateParsed.maxAgeDays !== undefined && rotateParsed.maxAgeDays !== null
        ? { maxAgeDays: rotateParsed.maxAgeDays }
        : {}),
      targetPercent: rotateParsed.targetPercent,
    },
  };
}

export function getManifestBlobStoredBytes(
  blob: Pick<BundleManifestBlob, "sizeBytes"> & { wireBytes?: number },
): number {
  if (typeof blob.wireBytes === "number" && Number.isFinite(blob.wireBytes) && blob.wireBytes >= 0) {
    return blob.wireBytes;
  }
  return blob.sizeBytes;
}

export function computeCloudflareR2FreeTierStatus(
  kind: RemoteKind,
  url: string,
  totalUsedBytes: number,
): CloudflareR2FreeTierStatus | null {
  if (!isCloudflareR2Remote(kind, url)) {
    return null;
  }
  return {
    provider: "cloudflare-r2",
    storageLimitBytes: CLOUDFLARE_R2_FREE_STORAGE_BYTES,
    safeRecommendedCapBytes: CLOUDFLARE_R2_SAFE_CAP_BYTES,
    classALimitMonthly: CLOUDFLARE_R2_FREE_CLASS_A_OPS,
    classBLimitMonthly: CLOUDFLARE_R2_FREE_CLASS_B_OPS,
    usagePercent: (totalUsedBytes / CLOUDFLARE_R2_FREE_STORAGE_BYTES) * 100,
  };
}

export function computeGoogleDriveFreeTierStatus(
  kind: RemoteKind,
  url: string,
  totalUsedBytes: number,
  quotaPolicy?: Pick<RemoteQuotaPolicyInput, "preset"> | null,
): GoogleDriveFreeTierStatus | null {
  if (!isGoogleDriveRemote(kind, url, quotaPolicy)) {
    return null;
  }
  return {
    provider: "google-drive",
    storageLimitBytes: GOOGLE_DRIVE_FREE_STORAGE_BYTES,
    safeRecommendedCapBytes: GOOGLE_DRIVE_SAFE_CAP_BYTES,
    usagePercent: (totalUsedBytes / GOOGLE_DRIVE_FREE_STORAGE_BYTES) * 100,
  };
}

export function computeRemoteFreeTierStatus(
  kind: RemoteKind,
  url: string,
  totalUsedBytes: number,
  quotaPolicy?: Pick<RemoteQuotaPolicyInput, "preset"> | null,
): RemoteFreeTierStatus | null {
  return (
    computeCloudflareR2FreeTierStatus(kind, url, totalUsedBytes) ??
    computeGoogleDriveFreeTierStatus(kind, url, totalUsedBytes, quotaPolicy)
  );
}

export function computeStorageQuotaStatus(input: {
  totalUsedBytes: number;
  policy: ResolvedRemoteQuotaPolicy;
  transportKind: RemoteKind;
  url: string;
}): StorageQuotaStatus {
  const freeTier = computeRemoteFreeTierStatus(
    input.transportKind,
    input.url,
    input.totalUsedBytes,
    input.policy,
  );
  const maxBytes = input.policy.maxBytes;
  const capUsagePercent = maxBytes !== null ? (input.totalUsedBytes / maxBytes) * 100 : null;
  const overCap = maxBytes !== null && input.totalUsedBytes > maxBytes;
  const overWarning =
    capUsagePercent !== null
      ? capUsagePercent >= input.policy.warnPercent
      : freeTier !== null
        ? freeTier.usagePercent >= input.policy.warnPercent
        : false;
  const usagePercent = capUsagePercent ?? freeTier?.usagePercent ?? null;

  return {
    usedBytes: input.totalUsedBytes,
    maxBytes,
    freeTierBytes: freeTier?.storageLimitBytes ?? null,
    overWarning,
    overCap,
    usagePercent,
  };
}

/**
 * Computes the complete set of bundle keys required to reconstruct the given `refNames`
 * (including incremental delta prerequisites via `baseSha`). When an exact `headSha` match
 * for a `baseSha` is not found among earlier bundles (e.g. a merge-base inside a multi-commit
 * bundle), conservatively marks all earlier bundles as required so no prerequisite is ever lost.
 */
export function collectRequiredBundleKeys(
  manifest: BundleManifest,
  refNames: Iterable<string>,
): Set<string> {
  const requiredKeys = new Set<string>();
  const indexByKey = new Map<string, number>();
  for (let i = 0; i < manifest.bundles.length; i += 1) {
    indexByKey.set(manifest.bundles[i]!.key, i);
  }

  const visited = new Set<number>();
  const worklist: number[] = [];

  for (const refName of refNames) {
    const refEntry = manifest.refs[refName];
    if (!refEntry) continue;
    const idx = indexByKey.get(refEntry.bundleKey);
    if (idx !== undefined && !visited.has(idx)) {
      visited.add(idx);
      worklist.push(idx);
    }
  }

  while (worklist.length > 0) {
    const idx = worklist.pop()!;
    const bundle = manifest.bundles[idx]!;
    requiredKeys.add(bundle.key);

    if (bundle.baseSha === null) {
      continue;
    }

    let matchedEarlier = false;
    for (let j = idx - 1; j >= 0; j -= 1) {
      if (manifest.bundles[j]!.headSha === bundle.baseSha) {
        matchedEarlier = true;
        if (!visited.has(j)) {
          visited.add(j);
          worklist.push(j);
        }
      }
    }

    if (!matchedEarlier) {
      for (let j = idx - 1; j >= 0; j -= 1) {
        if (!visited.has(j)) {
          visited.add(j);
          worklist.push(j);
        }
      }
    }
  }

  return requiredKeys;
}

export interface ManifestRefInspection {
  resolvableRefs: Array<[string, BundleManifestRef]>;
  unfetchedRefs: string[];
  pinnedBundleKeys: Set<string>;
}

export async function inspectManifestRefs(
  repo: HumaRepository,
  manifest: BundleManifest,
): Promise<ManifestRefInspection> {
  const resolvableRefs: Array<[string, BundleManifestRef]> = [];
  const unfetchedRefs: string[] = [];

  const entries = Object.entries(manifest.refs).sort(([a], [b]) => a.localeCompare(b));
  for (const [refName, refEntry] of entries) {
    const resolved = await repo.git.resolveRef(refEntry.commitSha);
    if (resolved) {
      resolvableRefs.push([refName, refEntry]);
    } else {
      unfetchedRefs.push(refName);
    }
  }

  const pinnedBundleKeys = collectRequiredBundleKeys(manifest, unfetchedRefs);
  return {
    resolvableRefs,
    unfetchedRefs,
    pinnedBundleKeys,
  };
}

export async function collectReferencedBlobShas(
  repo: HumaRepository,
  commitShas: Iterable<string>,
  concurrency?: number,
): Promise<Set<string>> {
  const uniqueShas = Array.from(new Set(commitShas));
  const resolvedConcurrency = resolveSyncConcurrency(concurrency);
  const referenced = new Set<string>();

  for (const sha of uniqueShas) {
    const pointers = await collectBlobPointersAtRef(repo, sha, {
      concurrency: resolvedConcurrency,
    });
    for (const entry of pointers) {
      referenced.add(entry.pointer.sha256);
    }
  }

  return referenced;
}

export async function computeRemoteQuotaFromManifest(input: {
  repo: HumaRepository;
  remoteName: string;
  transportKind: RemoteKind;
  url: string;
  manifest: BundleManifest | null;
  manifestBytes: number;
  policy?: RemoteQuotaPolicyInput | ResolvedRemoteQuotaPolicy | null;
  concurrency?: number;
}): Promise<RemoteQuotaReport> {
  const rawPolicy: RemoteQuotaPolicyInput | null | undefined = input.policy
    ? {
        ...input.policy,
        maxBytes: input.policy.maxBytes === null ? undefined : input.policy.maxBytes,
        rotate: input.policy.rotate ? { ...input.policy.rotate } : undefined,
      }
    : input.policy;
  const policy: ResolvedRemoteQuotaPolicy = resolveRemoteQuotaPolicy(rawPolicy);

  const measuredAt = new Date().toISOString();
  const manifest = input.manifest;
  if (!manifest) {
    const freeTier = computeRemoteFreeTierStatus(input.transportKind, input.url, 0, policy);
    return {
      remoteName: input.remoteName,
      remoteUrl: input.url,
      kind: input.transportKind,
      supported: true,
      measuredAt,
      manifestGeneration: 0,
      totalUsedBytes: 0,
      bundlesBytes: 0,
      bundleCount: 0,
      activeBundlesBytes: 0,
      supersededBundlesBytes: 0,
      supersededBundleCount: 0,
      blobsBytes: 0,
      blobCount: 0,
      referencedBlobsBytes: 0,
      orphanBlobsBytes: 0,
      orphanBlobCount: 0,
      manifestBytes: 0,
      reclaimableBytes: 0,
      activeRefCount: 0,
      oldestBlobAt: null,
      newestBundleAt: null,
      freeTier,
      policy,
      capUsagePercent: policy.maxBytes !== null ? 0 : null,
      overWarning: false,
      overCap: false,
      unfetchedRefs: [],
    };
  }

  const inspection = await inspectManifestRefs(input.repo, manifest);
  const requiredBundleKeys = collectRequiredBundleKeys(manifest, Object.keys(manifest.refs));

  let bundlesBytes = 0;
  let activeBundlesBytes = 0;
  let supersededBundlesBytes = 0;
  let supersededBundleCount = 0;
  let newestBundleAt: string | null = null;
  let newestBundleMs = -Infinity;

  for (const bundle of manifest.bundles) {
    bundlesBytes += bundle.sizeBytes;
    const createdMs = Date.parse(bundle.createdAt);
    if (!Number.isNaN(createdMs) && createdMs > newestBundleMs) {
      newestBundleMs = createdMs;
      newestBundleAt = bundle.createdAt;
    }

    if (requiredBundleKeys.has(bundle.key) || inspection.pinnedBundleKeys.has(bundle.key)) {
      activeBundlesBytes += bundle.sizeBytes;
    } else {
      supersededBundlesBytes += bundle.sizeBytes;
      supersededBundleCount += 1;
    }
  }

  const blobEntries = Object.entries(manifest.blobs);
  const blobCount = blobEntries.length;
  let blobsBytes = 0;
  let oldestBlobAt: string | null = null;
  let oldestBlobMs = Infinity;

  for (const [, blob] of blobEntries) {
    blobsBytes += getManifestBlobStoredBytes(blob);
    const uploadedMs = Date.parse(blob.uploadedAt);
    if (!Number.isNaN(uploadedMs) && uploadedMs < oldestBlobMs) {
      oldestBlobMs = uploadedMs;
      oldestBlobAt = blob.uploadedAt;
    }
  }

  let referencedBlobsBytes = 0;
  let orphanBlobsBytes = 0;
  let orphanBlobCount = 0;

  if (inspection.unfetchedRefs.length > 0) {
    // Conservative safety: when any active remote ref commit is not yet present locally,
    // treat ALL blobs as referenced so we never misclassify another device's blobs as orphans.
    referencedBlobsBytes = blobsBytes;
    orphanBlobsBytes = 0;
    orphanBlobCount = 0;
  } else {
    const activeCommitShas = inspection.resolvableRefs.map(([, entry]) => entry.commitSha);
    const referencedShas = await collectReferencedBlobShas(
      input.repo,
      activeCommitShas,
      input.concurrency,
    );
    for (const [sha, blob] of blobEntries) {
      const storedSize = getManifestBlobStoredBytes(blob);
      if (referencedShas.has(sha)) {
        referencedBlobsBytes += storedSize;
      } else {
        orphanBlobsBytes += storedSize;
        orphanBlobCount += 1;
      }
    }
  }

  const manifestBytes = Math.max(0, input.manifestBytes);
  const totalUsedBytes = bundlesBytes + blobsBytes + manifestBytes;
  const freeTier = computeRemoteFreeTierStatus(
    input.transportKind,
    input.url,
    totalUsedBytes,
    policy,
  );
  const status = computeStorageQuotaStatus({
    totalUsedBytes,
    policy,
    transportKind: input.transportKind,
    url: input.url,
  });
  const capUsagePercent =
    policy.maxBytes !== null ? (totalUsedBytes / policy.maxBytes) * 100 : null;
  const reclaimableBytes = supersededBundlesBytes + orphanBlobsBytes;

  return {
    remoteName: input.remoteName,
    remoteUrl: input.url,
    kind: input.transportKind,
    supported: true,
    measuredAt,
    manifestGeneration: manifest.generation,
    totalUsedBytes,
    bundlesBytes,
    bundleCount: manifest.bundles.length,
    activeBundlesBytes,
    supersededBundlesBytes,
    supersededBundleCount,
    blobsBytes,
    blobCount,
    referencedBlobsBytes,
    orphanBlobsBytes,
    orphanBlobCount,
    manifestBytes,
    reclaimableBytes,
    activeRefCount: Object.keys(manifest.refs).length,
    oldestBlobAt,
    newestBundleAt,
    freeTier,
    policy,
    capUsagePercent,
    overWarning: status.overWarning,
    overCap: status.overCap,
    unfetchedRefs: inspection.unfetchedRefs,
  };
}

export function buildUnsupportedQuotaReport(input: {
  remoteName: string;
  transportKind: RemoteKind;
  url: string;
  policy?: RemoteQuotaPolicyInput | null;
  reason?: string;
}): RemoteQuotaReport {
  const policy = resolveRemoteQuotaPolicy(input.policy);
  return {
    remoteName: input.remoteName,
    remoteUrl: input.url,
    kind: input.transportKind,
    supported: false,
    reason:
      input.reason ??
      `Remote "${input.remoteName}" (${input.transportKind}) does not expose an object-bundle manifest for storage quota estimation.`,
    measuredAt: new Date().toISOString(),
    manifestGeneration: 0,
    totalUsedBytes: 0,
    bundlesBytes: 0,
    bundleCount: 0,
    activeBundlesBytes: 0,
    supersededBundlesBytes: 0,
    supersededBundleCount: 0,
    blobsBytes: 0,
    blobCount: 0,
    referencedBlobsBytes: 0,
    orphanBlobsBytes: 0,
    orphanBlobCount: 0,
    manifestBytes: 0,
    reclaimableBytes: 0,
    activeRefCount: 0,
    oldestBlobAt: null,
    newestBundleAt: null,
    freeTier: null,
    policy,
    capUsagePercent: null,
    overWarning: false,
    overCap: false,
    unfetchedRefs: [],
  };
}

export function buildUnsupportedRotateResult(input: {
  remoteName: string;
  transportKind: RemoteKind;
  url: string;
  dryRun: boolean;
  policy?: RemoteQuotaPolicyInput | null;
  reason?: string;
}): RemoteRotateResult {
  const reason =
    input.reason ??
    `Remote "${input.remoteName}" (${input.transportKind}) does not support object-bundle storage rotation.`;
  const quotaAfter = buildUnsupportedQuotaReport({
    remoteName: input.remoteName,
    transportKind: input.transportKind,
    url: input.url,
    policy: input.policy,
    reason,
  });
  return {
    remoteName: input.remoteName,
    remoteUrl: input.url,
    kind: input.transportKind,
    supported: false,
    reason,
    dryRun: input.dryRun,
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
    quotaAfter,
  };
}

/**
 * Formats byte counts using decimal SI units (`B`, `KB`, `MB`, `GB`, `TB`)
 * matching Cloudflare R2 storage billing (10 GB = 10,000,000,000 bytes).
 */
export function formatQuotaBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes)) {
    return "0 B";
  }
  const abs = Math.abs(bytes);
  const sign = bytes < 0 ? "-" : "";
  if (abs < 1_000) {
    return `${sign}${Math.round(abs)} B`;
  }
  if (abs < 1_000_000) {
    return `${sign}${(abs / 1_000).toFixed(1)} KB`;
  }
  if (abs < 1_000_000_000) {
    return `${sign}${(abs / 1_000_000).toFixed(2)} MB`;
  }
  if (abs < 1_000_000_000_000) {
    return `${sign}${(abs / 1_000_000_000).toFixed(2)} GB`;
  }
  return `${sign}${(abs / 1_000_000_000_000).toFixed(2)} TB`;
}
