import type { TranslationBundle } from "./i18n.ts";
import type {
  BidirectionalSyncResult,
  ConfiguredRemote,
  DaemonState,
  DaemonStatusReport,
  PullProgressReport,
  RemoteQuotaExceedAction,
  RemoteQuotaPolicy,
  RemoteQuotaPreset,
  RemoteQuotaReport,
  StorageSyncResult,
  UploadProgressReport,
} from "./types.ts";

export const CLOUDFLARE_R2_FREE_STORAGE_BYTES = 10_000_000_000;
export const CLOUDFLARE_R2_SAFE_CAP_BYTES = 9_500_000_000;
export const CLOUDFLARE_R2_FREE_CLASS_A_OPS = 1_000_000;
export const CLOUDFLARE_R2_FREE_CLASS_B_OPS = 10_000_000;
export const GOOGLE_DRIVE_FREE_STORAGE_BYTES = 15_000_000_000;
export const GOOGLE_DRIVE_SAFE_CAP_BYTES = 14_000_000_000;
export const GOOGLE_DRIVE_FREE_TIER_DETECT_MAX_BYTES = 16_500_000_000;
export const DECIMAL_GB_BYTES = 1_000_000_000;

export const DEFAULT_R2_FREE_QUOTA_POLICY: RemoteQuotaPolicy = {
  preset: "r2-free",
  maxBytes: CLOUDFLARE_R2_SAFE_CAP_BYTES,
  warnPercent: 80,
  onExceed: "rotate",
  rotate: {
    compactBundles: true,
    keepRecentBundles: 2,
    pruneOrphanBlobs: true,
    evictOldestBlobs: false,
    targetPercent: 80,
  },
};

export const DEFAULT_GDRIVE_FREE_QUOTA_POLICY: RemoteQuotaPolicy = {
  preset: "gdrive-free",
  maxBytes: GOOGLE_DRIVE_SAFE_CAP_BYTES,
  warnPercent: 80,
  onExceed: "rotate",
  rotate: {
    compactBundles: true,
    keepRecentBundles: 2,
    pruneOrphanBlobs: true,
    evictOldestBlobs: false,
    targetPercent: 80,
  },
};

function trimFixed(value: number, digits: number): string {
  return value.toFixed(digits).replace(/\.0+$/, "").replace(/(\.\d*[1-9])0+$/, "$1");
}

/**
 * Formats byte counts in decimal SI units (1000-based) matching Cloudflare R2
 * and cloud object storage billing (e.g. 9_500_000_000 -> "9.5 GB",
 * 10_000_000_000 -> "10 GB", 142_600_000 -> "142.6 MB").
 */
export function formatQuotaBytes(bytes?: number | null): string {
  if (bytes === undefined || bytes === null || Number.isNaN(bytes) || bytes <= 0) {
    return "0 B";
  }
  if (bytes < 1_000) {
    return `${Math.round(bytes)} B`;
  }
  const kb = bytes / 1_000;
  if (kb < 1_000) {
    return `${trimFixed(kb, kb >= 100 ? 0 : 1)} KB`;
  }
  const mb = kb / 1_000;
  if (mb < 1_000) {
    return `${trimFixed(mb, mb >= 100 ? 1 : 1)} MB`;
  }
  const gb = mb / 1_000;
  if (gb < 1_000) {
    return `${trimFixed(gb, gb >= 100 ? 1 : 2)} GB`;
  }
  const tb = gb / 1_000;
  return `${trimFixed(tb, 2)} TB`;
}

export function isQuotaSupportedRemote(
  remote: Pick<ConfiguredRemote, "kind" | "providerHint">,
): boolean {
  return (
    remote.providerHint === "r2" ||
    remote.providerHint === "cf-r2" ||
    remote.providerHint === "gdrive" ||
    remote.providerHint === "s3" ||
    remote.providerHint === "oss" ||
    remote.providerHint === "webdav" ||
    remote.providerHint === "rclone" ||
    remote.providerHint === "huma-server" ||
    remote.kind === "cf-r2" ||
    remote.kind === "gdrive" ||
    remote.kind === "s3" ||
    remote.kind === "oss" ||
    remote.kind === "webdav" ||
    remote.kind === "local" ||
    remote.kind === "rclone" ||
    remote.kind === "huma-server"
  );
}

export function isEnterpriseServerRemote(
  remote: Pick<ConfiguredRemote, "kind" | "providerHint" | "url">,
): boolean {
  return (
    remote.providerHint === "huma-server" ||
    remote.kind === "huma-server" ||
    /^huma-server:\/\//i.test(remote.url)
  );
}

export function supportsModeAMaintenance(
  remote: Pick<ConfiguredRemote, "kind" | "providerHint" | "url">,
): boolean {
  return isQuotaSupportedRemote(remote) && !isEnterpriseServerRemote(remote);
}

export function isR2Remote(
  remote: Pick<ConfiguredRemote, "kind" | "providerHint" | "url">,
): boolean {
  return (
    remote.providerHint === "r2" ||
    remote.providerHint === "cf-r2" ||
    remote.kind === "cf-r2" ||
    /^r2:\/\//i.test(remote.url) ||
    /^cf-r2:\/\//i.test(remote.url)
  );
}

export function isGdriveRemote(
  remote: Pick<ConfiguredRemote, "kind" | "providerHint" | "url"> & {
    quota?: ConfiguredRemote["quota"];
  },
): boolean {
  return (
    remote.providerHint === "gdrive" ||
    remote.kind === "gdrive" ||
    /^gdrive:\/\//i.test(remote.url) ||
    /^rclone:\/\/huma-gdrive(?:[:/]|$)/i.test(remote.url) ||
    remote.quota?.preset === "gdrive-free"
  );
}

export type QuotaVisualTone = "normal" | "warn" | "danger";

export interface QuotaMeterSummary {
  hasCap: boolean;
  capBytes: number | null;
  providerTotalBytes: number | null;
  providerUsedBytes: number | null;
  providerUnlimited: boolean;
  barPercent: number;
  displayPercent: number | null;
  tone: QuotaVisualTone;
  compactLabel: string;
}

export interface GoogleDriveCapacityInfo {
  totalBytes: number | null;
  usedBytes: number | null;
  unlimited: boolean;
  isFreeTier: boolean;
  formattedTotal: string | null;
}

export function resolveGoogleDriveCapacity(
  report: RemoteQuotaReport | null | undefined,
): GoogleDriveCapacityInfo {
  if (!report) {
    return {
      totalBytes: null,
      usedBytes: null,
      unlimited: false,
      isFreeTier: false,
      formattedTotal: null,
    };
  }
  const providerTotal =
    typeof report.providerTotalBytes === "number" && report.providerTotalBytes > 0
      ? report.providerTotalBytes
      : typeof report.providerQuota?.totalBytes === "number" && report.providerQuota.totalBytes > 0
        ? report.providerQuota.totalBytes
        : null;
  const providerUsed =
    typeof report.providerUsedBytes === "number" && report.providerUsedBytes >= 0
      ? report.providerUsedBytes
      : typeof report.providerQuota?.usedBytes === "number" && report.providerQuota.usedBytes >= 0
        ? report.providerQuota.usedBytes
        : null;
  const providerUnlimited = Boolean(report.providerUnlimited ?? report.providerQuota?.unlimited);

  if (providerUnlimited) {
    return {
      totalBytes: null,
      usedBytes: providerUsed,
      unlimited: true,
      isFreeTier: false,
      formattedTotal: null,
    };
  }

  if (providerTotal !== null) {
    const isFree = providerTotal <= GOOGLE_DRIVE_FREE_TIER_DETECT_MAX_BYTES;
    return {
      totalBytes: providerTotal,
      usedBytes: providerUsed,
      unlimited: false,
      isFreeTier: isFree,
      formattedTotal: formatQuotaBytes(isFree ? GOOGLE_DRIVE_FREE_STORAGE_BYTES : providerTotal),
    };
  }

  // Fallback when live provider probe is unavailable: check explicit custom cap > 15 GiB first
  if (
    report.policy?.preset === "custom" &&
    typeof report.policy.maxBytes === "number" &&
    report.policy.maxBytes > GOOGLE_DRIVE_FREE_TIER_DETECT_MAX_BYTES
  ) {
    return {
      totalBytes: report.policy.maxBytes,
      usedBytes: providerUsed,
      unlimited: false,
      isFreeTier: false,
      formattedTotal: formatQuotaBytes(report.policy.maxBytes),
    };
  }

  if (report.freeTier?.provider === "google-drive") {
    return {
      totalBytes: report.freeTier.storageLimitBytes,
      usedBytes: providerUsed,
      unlimited: false,
      isFreeTier: true,
      formattedTotal: formatQuotaBytes(report.freeTier.storageLimitBytes),
    };
  }

  return {
    totalBytes: null,
    usedBytes: providerUsed,
    unlimited: report.policy?.preset === "unlimited",
    isFreeTier: false,
    formattedTotal: null,
  };
}

export function getQuotaMeterSummary(report: RemoteQuotaReport): QuotaMeterSummary {
  const providerTotalBytes =
    typeof report.providerTotalBytes === "number" && report.providerTotalBytes > 0
      ? report.providerTotalBytes
      : typeof report.providerQuota?.totalBytes === "number" && report.providerQuota.totalBytes > 0
        ? report.providerQuota.totalBytes
        : null;
  const providerUsedBytes =
    typeof report.providerUsedBytes === "number" && report.providerUsedBytes >= 0
      ? report.providerUsedBytes
      : typeof report.providerQuota?.usedBytes === "number" && report.providerQuota.usedBytes >= 0
        ? report.providerQuota.usedBytes
        : null;
  const providerUnlimited = Boolean(report.providerUnlimited ?? report.providerQuota?.unlimited);

  const policyCap =
    typeof report.policy.maxBytes === "number" && report.policy.maxBytes > 0
      ? report.policy.maxBytes
      : null;
  const isPaidOrUnlimitedDrive =
    providerUnlimited ||
    (providerTotalBytes !== null && providerTotalBytes > GOOGLE_DRIVE_FREE_TIER_DETECT_MAX_BYTES);

  // Auto-upgrade legacy default `gdrive-free` (14 GB) display when real Drive capacity is > 15 GiB or unlimited
  const isStaleGdriveFreeCap =
    report.policy.preset === "gdrive-free" &&
    policyCap === GOOGLE_DRIVE_SAFE_CAP_BYTES &&
    isPaidOrUnlimitedDrive;

  const effectivePolicyCap = isStaleGdriveFreeCap
    ? providerUnlimited
      ? null
      : providerTotalBytes
    : policyCap;

  const freeTierLimit = isPaidOrUnlimitedDrive ? null : (report.freeTier?.storageLimitBytes ?? null);
  const capBytes = effectivePolicyCap ?? providerTotalBytes ?? freeTierLimit;
  const hasCap = effectivePolicyCap !== null;

  const rawPercent =
    !isStaleGdriveFreeCap &&
    effectivePolicyCap !== null &&
    report.capUsagePercent !== null &&
    report.capUsagePercent !== undefined
      ? report.capUsagePercent
      : capBytes && capBytes > 0
        ? (report.totalUsedBytes / capBytes) * 100
        : null;

  const displayPercent =
    rawPercent !== null && Number.isFinite(rawPercent)
      ? Math.max(0, Math.round(rawPercent * 10) / 10)
      : null;

  const barPercent =
    displayPercent !== null
      ? Math.min(100, Math.max(report.totalUsedBytes > 0 ? 1.5 : 0, displayPercent))
      : 0;

  let tone: QuotaVisualTone = "normal";
  if (isStaleGdriveFreeCap) {
    const warnThreshold = report.policy.warnPercent ?? 80;
    if (capBytes && report.totalUsedBytes > capBytes) {
      tone = "danger";
    } else if (displayPercent !== null && displayPercent >= warnThreshold) {
      tone = "warn";
    }
  } else if (report.overCap || (displayPercent !== null && displayPercent >= 100)) {
    tone = "danger";
  } else if (report.overWarning) {
    tone = "warn";
  }

  const usedText = formatQuotaBytes(report.totalUsedBytes);
  const compactLabel = capBytes ? `${usedText} / ${formatQuotaBytes(capBytes)}` : usedText;

  return {
    hasCap,
    capBytes,
    providerTotalBytes,
    providerUsedBytes,
    providerUnlimited,
    barPercent,
    displayPercent,
    tone,
    compactLabel,
  };
}

export type OverviewProviderIconKind =
  | "gdrive"
  | "r2"
  | "s3"
  | "oss"
  | "webdav"
  | "enterprise"
  | "local"
  | "rclone"
  | "git";

export interface OverviewProviderBadge {
  icon: OverviewProviderIconKind;
  label: string;
  tooltip: string;
}

export interface OverviewQuotaDisplay {
  /** Clean quota subtitle (e.g. "4.5 MB / 32.99 TB") without trailing "· origin" truncation. */
  subtitle: string;
  /** Full hover tooltip with remote name, quota pair, and URL. */
  subtitleTooltip: string;
  /** Concise provider pill that never duplicates total capacity already displayed in subtitle. */
  providerBadge: OverviewProviderBadge | null;
}

/**
 * Resolves the editorial Overview & Tray Popover quota subtitle, tooltip, and concise provider badge.
 * Never appends `· <remoteName>` after `compactLabel` (preventing `4.5 MB / 32.99 TB · ...` clipping)
 * and never repeats paid/custom total capacity inside the provider pill (e.g. shows `Google Drive`
 * instead of `Google Drive 32.99 TB`).
 */
export function resolveOverviewQuotaDisplay(
  remote: Pick<ConfiguredRemote, "name" | "url" | "kind" | "providerHint" | "quota"> | null | undefined,
  quotaReport: RemoteQuotaReport | null | undefined,
  quotaSummary: QuotaMeterSummary | null | undefined,
  tr: TranslationBundle,
): OverviewQuotaDisplay {
  if (!remote) {
    return {
      subtitle: tr.popover.quotaNoRemote,
      subtitleTooltip: tr.popover.quotaNoRemote,
      providerBadge: null,
    };
  }

  const subtitle = quotaSummary ? quotaSummary.compactLabel : remote.name;
  const subtitleTooltip = quotaSummary
    ? `${remote.name} · ${quotaSummary.compactLabel}${remote.url ? ` (${remote.url})` : ""}`
    : `${remote.name}${remote.url ? ` · ${remote.url}` : ""}`;

  const gdrive = isGdriveRemote(remote);
  const r2 = isR2Remote(remote);
  const enterprise = isEnterpriseServerRemote(remote);
  const activeFreeTier = quotaSummary && quotaReport?.freeTier ? quotaReport.freeTier : null;

  if (gdrive) {
    const gdriveCap = quotaSummary ? resolveGoogleDriveCapacity(quotaReport) : null;
    const isFree = Boolean(
      gdriveCap
        ? gdriveCap.isFreeTier
        : activeFreeTier?.provider === "google-drive" || remote.quota?.preset === "gdrive-free",
    );
    const label = isFree ? tr.quota.overviewGdriveFreePill : tr.quota.overviewGdrivePill;
    const context = gdriveCap?.unlimited
      ? tr.quota.gdriveUnlimitedContext
      : isFree && activeFreeTier
        ? tr.quota.gdriveFreeContext(activeFreeTier.usagePercent)
        : gdriveCap?.formattedTotal &&
            quotaSummary?.displayPercent !== null &&
            quotaSummary?.displayPercent !== undefined
          ? tr.quota.gdriveStorageContext(quotaSummary.displayPercent, gdriveCap.formattedTotal)
          : tr.quota.overviewPillTitle;

    return {
      subtitle,
      subtitleTooltip,
      providerBadge: {
        icon: "gdrive",
        label,
        tooltip: `${remote.name} · ${context}`,
      },
    };
  }

  if (r2) {
    const hasLargerPaidCap =
      typeof quotaSummary?.capBytes === "number" &&
      quotaSummary.capBytes > CLOUDFLARE_R2_FREE_STORAGE_BYTES;
    const isFree = Boolean(
      !hasLargerPaidCap &&
        (activeFreeTier?.provider === "cloudflare-r2" || remote.quota?.preset === "r2-free"),
    );
    const label = isFree ? tr.quota.overviewR2FreePill : tr.quota.overviewR2Pill;
    const context = activeFreeTier
      ? tr.quota.r2FreeContext(activeFreeTier.usagePercent)
      : tr.quota.overviewPillTitle;

    return {
      subtitle,
      subtitleTooltip,
      providerBadge: {
        icon: "r2",
        label,
        tooltip: `${remote.name} · ${context}`,
      },
    };
  }

  if (enterprise) {
    return {
      subtitle,
      subtitleTooltip,
      providerBadge: {
        icon: "enterprise",
        label: tr.quota.overviewEnterprisePill,
        tooltip: `${remote.name} · ${tr.remotes.providers["huma-server"]}`,
      },
    };
  }

  if (remote.providerHint === "oss" || remote.kind === "oss") {
    return {
      subtitle,
      subtitleTooltip,
      providerBadge: {
        icon: "oss",
        label: tr.quota.overviewOssPill,
        tooltip: `${remote.name} · ${tr.remotes.providers.oss}`,
      },
    };
  }

  if (remote.providerHint === "s3" || remote.kind === "s3") {
    return {
      subtitle,
      subtitleTooltip,
      providerBadge: {
        icon: "s3",
        label: tr.quota.overviewS3Pill,
        tooltip: `${remote.name} · ${tr.remotes.providers.s3}`,
      },
    };
  }

  if (remote.providerHint === "webdav" || remote.kind === "webdav") {
    return {
      subtitle,
      subtitleTooltip,
      providerBadge: {
        icon: "webdav",
        label: tr.quota.overviewWebdavPill,
        tooltip: `${remote.name} · ${tr.remotes.providers.webdav}`,
      },
    };
  }

  if (remote.providerHint === "local-folder" || remote.kind === "local") {
    return {
      subtitle,
      subtitleTooltip,
      providerBadge: {
        icon: "local",
        label: tr.quota.overviewLocalPill,
        tooltip: `${remote.name} · ${tr.remotes.providers["local-folder"]}`,
      },
    };
  }

  if (remote.providerHint === "rclone" || remote.kind === "rclone") {
    return {
      subtitle,
      subtitleTooltip,
      providerBadge: {
        icon: "rclone",
        label: tr.quota.overviewRclonePill,
        tooltip: `${remote.name} · ${tr.remotes.providers.rclone}`,
      },
    };
  }

  return {
    subtitle,
    subtitleTooltip,
    providerBadge: {
      icon: "git",
      label: tr.quota.overviewGitPill,
      tooltip: `${remote.name} · ${tr.remotes.providers["git-remote"]}`,
    },
  };
}

/**
 * Formats Plan C packfile storage breakdown (`v2/packfiles/*.hpak`) when present,
 * e.g. `大包容器: 18 个 (142 MB)` or `Packfiles: 18 (142 MB)`.
 */
export function formatPackfileSummary(
  report: Pick<RemoteQuotaReport, "packfileCount" | "packfilesBytes"> | null | undefined,
  tr: TranslationBundle,
): string | null {
  if (!report) return null;
  const count = typeof report.packfileCount === "number" ? report.packfileCount : null;
  const bytes = typeof report.packfilesBytes === "number" ? report.packfilesBytes : null;
  if ((count === null || count <= 0) && (bytes === null || bytes <= 0)) {
    return null;
  }
  if (count !== null && count > 0) {
    return `${tr.maintenance.packfilesLabel}: ${tr.maintenance.packfilesCount(count)} (${formatQuotaBytes(bytes ?? 0)})`;
  }
  return `${tr.maintenance.packfilesLabel}: ${formatQuotaBytes(bytes ?? 0)}`;
}

export interface HonestSyncCoverageInput {
  /** Total sessions in the current scope (all agents or one selected agent). */
  scopedTotal: number;
  /** Locally snapshotted ("synced") sessions in the current scope. */
  scopedLocallySynced: number;
  /** True when the scope covers all agents (Overview or Popover "All"). */
  isAllScope: boolean;
  /** True when a default cloud remote is configured. */
  hasCloudRemote: boolean;
  /** Pending outbox events awaiting remote upload (`daemon.state.pendingUploadCommits`). */
  pendingUploadCommits: number;
  /** Distinct sessions awaiting remote upload (`daemon.state.pendingUploadSessions`). */
  pendingUploadSessions?: number | null;
}

export interface HonestSyncCoverageResult {
  /** Honestly cloud+local synced sessions in scope. */
  syncedCount: number;
  /** Total sessions in scope. */
  totalCount: number;
  /** Local unsnapshotted sessions in scope. */
  localPendingSessions: number;
  /** Distinct sessions pending cloud upload (bounded by locally synced sessions in all-scope). */
  cloudPendingSessions: number;
  /** Raw pending upload commits when a cloud remote exists (`0` in local-only mode). */
  pendingUploadCommits: number;
  /** True when a cloud remote has pending uploads (`pendingUploadCommits > 0 || pendingUploadSessions > 0`). */
  hasCloudPending: boolean;
  /** True when either local or cloud sync work remains pending. */
  hasPendingWork: boolean;
  /** Honest percentage `0..100` — strictly `<= 99` whenever cloud or local work is still pending. */
  percent: number;
}

/**
 * Computes honest sync coverage across both local snapshots and remote cloud outbox state.
 * Never reports `100%` synced when a cloud remote still has pending upload commits or sessions.
 */
export function computeHonestSyncCoverage(
  input: HonestSyncCoverageInput,
): HonestSyncCoverageResult {
  const totalCount = Math.max(0, Math.round(Number.isFinite(input.scopedTotal) ? input.scopedTotal : 0));
  const locallySynced = Math.min(
    totalCount,
    Math.max(0, Math.round(Number.isFinite(input.scopedLocallySynced) ? input.scopedLocallySynced : 0)),
  );
  const localPendingSessions = Math.max(0, totalCount - locallySynced);

  const pendingUploadCommits = input.hasCloudRemote
    ? Math.max(0, Math.round(Number.isFinite(input.pendingUploadCommits) ? input.pendingUploadCommits : 0))
    : 0;
  const rawPendingSessions =
    input.hasCloudRemote &&
    typeof input.pendingUploadSessions === "number" &&
    Number.isFinite(input.pendingUploadSessions)
      ? Math.max(0, Math.round(input.pendingUploadSessions))
      : 0;

  const hasCloudPending =
    input.hasCloudRemote && (pendingUploadCommits > 0 || rawPendingSessions > 0);

  let cloudPendingSessions = 0;
  let syncedCount = locallySynced;

  if (hasCloudPending && input.isAllScope) {
    cloudPendingSessions =
      totalCount > 0
        ? Math.min(locallySynced, Math.max(rawPendingSessions, pendingUploadCommits > 0 ? 1 : 0))
        : rawPendingSessions;
    syncedCount = Math.max(0, locallySynced - cloudPendingSessions);
  } else if (hasCloudPending) {
    cloudPendingSessions = rawPendingSessions;
  }

  const hasPendingWork = localPendingSessions > 0 || hasCloudPending;
  let percent = totalCount > 0 ? Math.round((syncedCount / totalCount) * 100) : hasCloudPending ? 0 : 100;
  if (hasPendingWork && percent >= 100) {
    percent = 99;
  }
  percent = Math.max(0, Math.min(100, percent));

  return {
    syncedCount,
    totalCount,
    localPendingSessions,
    cloudPendingSessions,
    pendingUploadCommits,
    hasCloudPending,
    hasPendingWork,
    percent,
  };
}

export type PopoverHeroTone = "healthy" | "warn" | "pull" | "danger";

export function isDaemonPulling(
  state: Pick<DaemonState, "phase" | "pullProgress"> | null | undefined,
): boolean {
  return Boolean(state && (state.phase === "pulling" || state.pullProgress));
}

export function isDaemonUploading(
  state: Pick<DaemonState, "phase" | "uploadProgress" | "pullProgress"> | null | undefined,
): boolean {
  if (!state || isDaemonPulling(state)) return false;
  return Boolean(
    state.phase === "uploading" ||
      state.phase === "snapshotting" ||
      (state.uploadProgress && state.uploadProgress.totalObjects > 0),
  );
}

/**
 * Computes a determinate `2..100` pull progress percentage, or `null` when
 * indeterminate (e.g. during initial remote listing before totals are known).
 */
export function computePullProgressPercent(
  progress: PullProgressReport | null | undefined,
): number | null {
  if (!progress) return null;
  if (progress.stage === "listing" && progress.totalWaves === 0 && progress.totalObjects === 0) {
    return null;
  }
  if (progress.totalBytes > 0 && progress.downloadedBytes > 0) {
    return Math.min(
      100,
      Math.max(2, Math.round((progress.downloadedBytes / progress.totalBytes) * 100)),
    );
  }
  if (progress.totalObjects > 0 && progress.completedObjects > 0) {
    return Math.min(
      100,
      Math.max(2, Math.round((progress.completedObjects / progress.totalObjects) * 100)),
    );
  }
  if (progress.totalWaves > 0 && progress.completedWaves > 0) {
    return Math.min(
      100,
      Math.max(2, Math.round((progress.completedWaves / progress.totalWaves) * 100)),
    );
  }
  if (progress.totalObjects > 0 || progress.totalWaves > 0) {
    return 2;
  }
  return null;
}

export function formatPullStageLabel(
  stage: string | null | undefined,
  tr: TranslationBundle,
): string {
  switch (stage) {
    case "listing":
      return tr.overview.pullStageListing;
    case "downloading-wal":
      return tr.overview.pullStageDownloadingWal;
    case "applying":
      return tr.overview.pullStageApplying;
    case "downloading-packs":
    default:
      return tr.overview.pullStageDownloadingPacks;
  }
}

/**
 * Formats a compact, zero-overflow pull status string for the 368x452 Popover
 * hero meta & footer (e.g. `拉取中 3/10 波 · +42 会话` or `正在检查云端更新…`).
 */
export function formatPopoverPullSummary(
  progress: PullProgressReport | null | undefined,
  tr: TranslationBundle,
): string {
  if (!progress) return tr.popover.pullCheckingLive;
  if (progress.stage === "listing" && progress.totalWaves === 0 && progress.totalObjects === 0) {
    return tr.popover.pullCheckingLive;
  }
  if (progress.totalWaves > 0) {
    const wave = Math.min(progress.totalWaves, Math.max(1, progress.completedWaves || 1));
    if (progress.pulledSessions > 0) {
      return tr.popover.pullWavesWithSessions(wave, progress.totalWaves, progress.pulledSessions);
    }
    return tr.popover.pullWavesOnly(wave, progress.totalWaves);
  }
  if (progress.totalObjects > 0) {
    return tr.popover.daemonPulling(progress.completedObjects, progress.totalObjects);
  }
  if (progress.pulledSessions > 0) {
    return tr.popover.pullSessionsOnly(progress.pulledSessions);
  }
  return tr.popover.pullCheckingLive;
}

/**
 * Formats the rich single-line desktop Pull Progress strip summary for Overview & Remotes:
 * e.g. `正在从云端拉取 · 波次 3/10 · 48/120 对象 · 128 MB · 已入库 42 会话`.
 */
export function formatOverviewPullStripText(
  progress: PullProgressReport | null | undefined,
  tr: TranslationBundle,
): string {
  if (!progress) return tr.overview.pullStageListing;
  const parts: string[] = [formatPullStageLabel(progress.stage, tr)];
  if (progress.totalWaves > 0) {
    const wave = Math.min(progress.totalWaves, Math.max(1, progress.completedWaves || 1));
    parts.push(tr.remotes.uploadWaveLabel(wave, progress.totalWaves));
  }
  if (progress.totalObjects > 0) {
    parts.push(tr.remotes.uploadObjectsCount(progress.completedObjects, progress.totalObjects));
  }
  if (progress.downloadedBytes > 0) {
    if (progress.totalBytes > 0 && progress.totalBytes >= progress.downloadedBytes) {
      parts.push(
        `${formatQuotaBytes(progress.downloadedBytes)} / ${formatQuotaBytes(progress.totalBytes)}`,
      );
    } else {
      parts.push(formatQuotaBytes(progress.downloadedBytes));
    }
  }
  if (progress.pulledSessions > 0) {
    parts.push(tr.overview.pullAppliedSessions(progress.pulledSessions));
  }
  return parts.join(" · ");
}

export interface PopoverUploadLaneInput {
  syncCoverage: HonestSyncCoverageResult;
  scopedTotal: number;
  isAllScope: boolean;
  hasCloudRemote: boolean;
  isUploading: boolean;
  uploadProgress:
    | Pick<
        UploadProgressReport,
        "completedObjects" | "totalObjects" | "completedBytes" | "totalBytes" | "waveIndex" | "totalWaves"
      >
    | null
    | undefined;
  pendingUploadSessions: number;
}

/**
 * Formats the concise single-line text for the Popover's Upload (`↑`) lane
 * without repeating status words or truncating session counts.
 */
export function formatPopoverUploadLaneText(
  input: PopoverUploadLaneInput,
  tr: TranslationBundle,
): string {
  const {
    syncCoverage,
    scopedTotal,
    isAllScope,
    hasCloudRemote,
    isUploading,
    uploadProgress,
    pendingUploadSessions,
  } = input;

  if (isUploading) {
    if (uploadProgress && uploadProgress.totalWaves > 0 && uploadProgress.totalBytes > 0) {
      const wave = Math.min(uploadProgress.totalWaves, Math.max(1, uploadProgress.waveIndex || 1));
      return tr.popover.uploadLaneWavesBytes(
        wave,
        uploadProgress.totalWaves,
        formatQuotaBytes(uploadProgress.completedBytes),
        formatQuotaBytes(uploadProgress.totalBytes),
      );
    }
    if (uploadProgress && uploadProgress.totalObjects > 0) {
      return tr.popover.daemonUploading(uploadProgress.completedObjects, uploadProgress.totalObjects);
    }
    if (pendingUploadSessions > 0) {
      return tr.popover.pendingUploadSessionsCount(pendingUploadSessions);
    }
    return tr.popover.stateSyncing;
  }

  if (scopedTotal === 0) {
    if (syncCoverage.hasCloudPending && pendingUploadSessions > 0) {
      return tr.popover.pendingUploadSessionsCount(pendingUploadSessions);
    }
    return tr.popover.noSessionsYet;
  }

  if (syncCoverage.hasPendingWork) {
    if (syncCoverage.hasCloudPending) {
      return pendingUploadSessions > 0
        ? tr.popover.pendingUploadSessionsCount(
            isAllScope ? syncCoverage.cloudPendingSessions : pendingUploadSessions,
          )
        : tr.popover.pendingUploadItemsCount(syncCoverage.pendingUploadCommits);
    }
    return tr.popover.pendingCount(syncCoverage.localPendingSessions);
  }

  return hasCloudRemote
    ? tr.popover.uploadedRatio(syncCoverage.syncedCount, syncCoverage.totalCount)
    : tr.popover.localTrackedRatio(syncCoverage.syncedCount, syncCoverage.totalCount);
}

/**
 * Formats the concise single-line text for the Popover's Download / Pull (`↓`) lane
 * during live streaming pull waves or idle cross-device state.
 */
export function formatPopoverPullLaneText(
  input: {
    isPulling: boolean;
    pullProgress: PullProgressReport | null | undefined;
    remoteSessionsCount: number;
  },
  tr: TranslationBundle,
): string {
  const { isPulling, pullProgress, remoteSessionsCount } = input;
  if (isPulling) {
    if (!pullProgress) return tr.popover.pullCheckingLive;
    if (pullProgress.stage === "listing" && pullProgress.totalWaves === 0 && pullProgress.totalObjects === 0) {
      return tr.popover.pullCheckingLive;
    }
    if (pullProgress.totalWaves > 0) {
      const wave = Math.min(pullProgress.totalWaves, Math.max(1, pullProgress.completedWaves || 1));
      if (pullProgress.pulledSessions > 0) {
        return tr.popover.pullLaneWavesSessions(
          wave,
          pullProgress.totalWaves,
          pullProgress.pulledSessions,
        );
      }
      if (pullProgress.totalBytes > 0 && pullProgress.downloadedBytes > 0) {
        return tr.popover.pullLaneWavesBytes(
          wave,
          pullProgress.totalWaves,
          formatQuotaBytes(pullProgress.downloadedBytes),
          formatQuotaBytes(pullProgress.totalBytes),
        );
      }
      return tr.popover.pullWavesOnly(wave, pullProgress.totalWaves);
    }
    if (pullProgress.totalObjects > 0) {
      return tr.popover.daemonPulling(pullProgress.completedObjects, pullProgress.totalObjects);
    }
    return tr.popover.pullCheckingLive;
  }

  if (remoteSessionsCount > 0) {
    return tr.popover.pullLaneRemoteSessions(remoteSessionsCount);
  }
  return tr.popover.pullLaneUpToDate;
}

export interface SyncOutcomeCounts {
  pulledSessions: number;
  pulledTurns: number;
  pushedSessions: number;
  anyPulled: boolean;
  anyPushed: boolean;
}

/**
 * Extracts honest pulled & pushed counts from an explicit `git_pull` / `git_sync` /
 * `daemon_sync_now` response together with before/after daemon state snapshots.
 */
export function extractSyncOutcomeCounts(
  res: Partial<StorageSyncResult & BidirectionalSyncResult> | null | undefined,
  prevDaemon: DaemonStatusReport | null | undefined,
  nextDaemon: DaemonStatusReport | null | undefined,
  options?: { prevSessionCount?: number; nextSessionCount?: number },
): SyncOutcomeCounts {
  const prevPullAt = prevDaemon?.state?.lastPullAt ?? null;
  const nextPullAt = nextDaemon?.state?.lastPullAt ?? null;
  const pullAtAdvanced = Boolean(nextPullAt && nextPullAt !== prevPullAt);

  const sessionDelta =
    typeof options?.prevSessionCount === "number" && typeof options?.nextSessionCount === "number"
      ? Math.max(0, options.nextSessionCount - options.prevSessionCount)
      : 0;

  let pulledSessions =
    typeof res?.pulledSessions === "number" && res.pulledSessions >= 0
      ? res.pulledSessions
      : pullAtAdvanced && typeof nextDaemon?.state?.lastPullSessions === "number"
        ? Math.max(0, nextDaemon.state.lastPullSessions)
        : 0;

  let pulledTurns =
    typeof res?.pulledTurns === "number" && res.pulledTurns >= 0
      ? res.pulledTurns
      : typeof res?.turnsIndexed === "number" && res.turnsIndexed >= 0
        ? res.turnsIndexed
        : pullAtAdvanced && typeof nextDaemon?.state?.lastPullTurns === "number"
          ? Math.max(0, nextDaemon.state.lastPullTurns)
          : 0;

  // Fallback to parsing structured backend message ("Pulled X events (Y turns, Z snapshots)")
  if (pulledTurns === 0 && typeof res?.message === "string") {
    const turnsMatch = /(\d+)\s+turns?\b/i.exec(res.message);
    if (turnsMatch) {
      pulledTurns = Number.parseInt(turnsMatch[1], 10) || 0;
    }
  }
  if (pulledSessions === 0 && sessionDelta > 0 && (res?.pulled || res?.updated || pullAtAdvanced)) {
    pulledSessions = sessionDelta;
  }
  if (pulledSessions === 0 && typeof res?.snapshotsIndexed === "number" && res.snapshotsIndexed > 0) {
    pulledSessions = res.snapshotsIndexed;
  }

  const prevPendingSessions = prevDaemon?.state?.pendingUploadSessions ?? 0;
  const nextPendingSessions = nextDaemon?.state?.pendingUploadSessions ?? 0;
  const uploadedSessionDrop = Math.max(0, prevPendingSessions - nextPendingSessions);

  let pushedSessions =
    typeof res?.pushedSessions === "number" && res.pushedSessions >= 0
      ? res.pushedSessions
      : uploadedSessionDrop;
  if (pushedSessions === 0 && res?.pushed) {
    const syncSummary = nextDaemon?.state?.lastSync;
    const syncedSessions =
      (syncSummary?.ingestedCreated ?? 0) + (syncSummary?.ingestedUpdated ?? 0);
    if (syncedSessions > 0) {
      pushedSessions = syncedSessions;
    }
  }

  const anyPulled = Boolean(
    pulledSessions > 0 || pulledTurns > 0 || res?.pulled || res?.updated,
  );
  const anyPushed = Boolean(pushedSessions > 0 || res?.pushed);

  return {
    pulledSessions,
    pulledTurns,
    pushedSessions,
    anyPulled,
    anyPushed,
  };
}

export interface PopoverHeroMetricInput {
  syncCoverage: HonestSyncCoverageResult;
  scopedTotal: number;
  isAllScope: boolean;
  isUploading: boolean;
  isPulling?: boolean;
  isError: boolean;
  uploadProgress: Pick<UploadProgressReport, "completedObjects" | "totalObjects"> | null | undefined;
  pullProgress?: PullProgressReport | null | undefined;
  pendingUploadSessions: number;
  remoteSessionsCount?: number;
  quotaSummary: QuotaMeterSummary | null;
  quotaSubtitle: string;
}

export interface PopoverHeroMetricResult {
  label: string;
  rightMeta: string;
  percentText: string;
  statusText: string;
  baselineNote: string;
  barPercent: number;
  tone: PopoverHeroTone;
}

/**
 * Resolves the menubar popover's Hero sync coverage / cloud storage display.
 *
 * Strictly monotonic invariant (v2.1.2):
 * NEVER replaces the hero `percentText` / `barPercent` / `baselineNote` with per-run
 * `uploadProgress.completedObjects / uploadProgress.totalObjects` (which only tracks
 * remaining objects in the current wave/run and previously bounced `96% -> 4% -> 59% -> 96%`).
 * When `scopedTotal > 0`, percentage & ratio stay anchored to `computeHonestSyncCoverage(...)`
 * while active wave/object progress surfaces in `statusText` and `rightMeta`.
 */
export function resolvePopoverHeroMetric(
  input: PopoverHeroMetricInput,
  tr: TranslationBundle,
): PopoverHeroMetricResult {
  const {
    syncCoverage,
    scopedTotal,
    isAllScope,
    isUploading,
    isPulling = false,
    isError,
    uploadProgress,
    pullProgress = null,
    pendingUploadSessions,
    remoteSessionsCount = 0,
    quotaSummary,
    quotaSubtitle,
  } = input;

  const hasActiveObjectProgress = Boolean(
    !isPulling && isUploading && uploadProgress && uploadProgress.totalObjects > 0,
  );
  const liveUploadMeta =
    hasActiveObjectProgress && uploadProgress
      ? tr.popover.daemonUploading(uploadProgress.completedObjects, uploadProgress.totalObjects)
      : null;
  const livePullMeta = isPulling ? formatPopoverPullSummary(pullProgress, tr) : null;

  if (scopedTotal > 0) {
    const pendingOrQuotaMeta = syncCoverage.hasCloudPending
      ? pendingUploadSessions > 0
        ? tr.popover.pendingUploadSessionsCount(
            isAllScope ? syncCoverage.cloudPendingSessions : pendingUploadSessions,
          )
        : tr.popover.pendingUploadItemsCount(syncCoverage.pendingUploadCommits)
      : syncCoverage.localPendingSessions > 0
        ? tr.popover.pendingCount(syncCoverage.localPendingSessions)
        : remoteSessionsCount > 0
          ? tr.popover.remoteSessionsCompact(remoteSessionsCount)
          : isAllScope && quotaSummary
            ? quotaSubtitle
            : tr.popover.pendingCount(0);

    return {
      label: tr.popover.syncCoverage,
      rightMeta: livePullMeta ?? liveUploadMeta ?? pendingOrQuotaMeta,
      percentText: `${syncCoverage.percent}%`,
      statusText: isPulling
        ? tr.popover.statePulling
        : isUploading
          ? tr.popover.stateSyncing
          : tr.popover.syncedStatus,
      baselineNote: tr.popover.syncedRatio(syncCoverage.syncedCount, syncCoverage.totalCount),
      barPercent: syncCoverage.percent,
      tone: isError
        ? "danger"
        : isPulling
          ? "pull"
          : isUploading || syncCoverage.hasPendingWork
            ? "warn"
            : "healthy",
    };
  }

  if (isPulling) {
    const pullPct = computePullProgressPercent(pullProgress);
    const baseline =
      pullProgress && pullProgress.pulledSessions > 0
        ? tr.popover.pullBaselineSessions(pullProgress.pulledSessions)
        : tr.popover.pullCheckingLive;
    return {
      label: tr.popover.syncCoverage,
      rightMeta: livePullMeta ?? tr.popover.pullCheckingLive,
      percentText: pullPct !== null ? `${pullPct}%` : "…",
      statusText: tr.popover.statePulling,
      baselineNote: baseline,
      barPercent: pullPct ?? 18,
      tone: isError ? "danger" : "pull",
    };
  }

  if (syncCoverage.hasCloudPending || hasActiveObjectProgress) {
    const pendingMeta =
      pendingUploadSessions > 0
        ? tr.popover.pendingUploadSessionsCount(pendingUploadSessions)
        : syncCoverage.pendingUploadCommits > 0
          ? tr.popover.pendingUploadItemsCount(syncCoverage.pendingUploadCommits)
          : liveUploadMeta ?? tr.popover.pendingCount(0);
    return {
      label: tr.popover.syncCoverage,
      rightMeta: liveUploadMeta ?? pendingMeta,
      percentText: "0%",
      statusText: isUploading ? tr.popover.stateSyncing : tr.popover.syncedStatus,
      baselineNote: pendingMeta,
      barPercent: 0,
      tone: isError ? "danger" : "warn",
    };
  }

  if (isAllScope && quotaSummary && quotaSummary.displayPercent !== null) {
    const remainingPct = Math.max(0, Math.min(100, Math.round(100 - quotaSummary.displayPercent)));
    return {
      label: tr.popover.cloudStorage,
      rightMeta: quotaSubtitle,
      percentText: `${remainingPct}%`,
      statusText: tr.popover.availableStatus,
      baselineNote: quotaSummary.compactLabel,
      barPercent: remainingPct,
      tone:
        quotaSummary.tone === "danger"
          ? "danger"
          : quotaSummary.tone === "warn"
            ? "warn"
            : "healthy",
    };
  }

  return {
    label: tr.popover.syncCoverage,
    rightMeta: tr.popover.pendingCount(0),
    percentText: "100%",
    statusText: isUploading ? tr.popover.stateSyncing : tr.popover.syncedStatus,
    baselineNote: tr.popover.noSessionsYet,
    barPercent: 100,
    tone: isError ? "danger" : isUploading ? "warn" : "healthy",
  };
}

export interface HumanQuotaBreakdownItem {
  key: "packfiles" | "session-data" | "provider-context";
  label?: string;
  value?: string;
  mutedDetail?: string;
}

/**
 * Builds plain-language, non-zero storage breakdown items for `RemotesView`,
 * hiding internal WAL/Epoch plumbing (`WAL 日志`, `Epoch 基线`) and zero-byte rows.
 */
export function buildHumanQuotaBreakdownItems(
  report: Pick<
    RemoteQuotaReport,
    | "packfileCount"
    | "packfilesBytes"
    | "packsBytes"
    | "chunksBytes"
    | "bundlesBytes"
    | "blobsBytes"
  >,
  providerContextLabel: string | null,
  tr: TranslationBundle,
): HumanQuotaBreakdownItem[] {
  const items: HumanQuotaBreakdownItem[] = [];

  const packfileCount = typeof report.packfileCount === "number" ? report.packfileCount : 0;
  const packfilesBytes = typeof report.packfilesBytes === "number" ? report.packfilesBytes : 0;
  if (packfileCount > 0 || packfilesBytes > 0) {
    if (packfileCount > 0) {
      items.push({
        key: "packfiles",
        label: tr.maintenance.archivePacksLabel,
        value: tr.maintenance.packfilesCount(packfileCount),
        mutedDetail: `(${formatQuotaBytes(packfilesBytes)})`,
      });
    } else {
      items.push({
        key: "packfiles",
        label: tr.maintenance.archivePacksLabel,
        value: formatQuotaBytes(packfilesBytes),
      });
    }
  }

  const hasV2Counters =
    report.packsBytes !== undefined ||
    report.chunksBytes !== undefined ||
    report.packfilesBytes !== undefined ||
    report.packfileCount !== undefined;
  const sessionDataBytes = hasV2Counters
    ? Math.max(0, report.packsBytes ?? 0) + Math.max(0, report.chunksBytes ?? 0)
    : Math.max(0, report.bundlesBytes ?? 0) + Math.max(0, report.blobsBytes ?? 0);

  if (sessionDataBytes > 0) {
    items.push({
      key: "session-data",
      label: tr.maintenance.sessionDataLabel,
      value: formatQuotaBytes(sessionDataBytes),
    });
  }

  if (providerContextLabel) {
    items.push({
      key: "provider-context",
      mutedDetail: providerContextLabel,
    });
  }

  return items;
}

export interface QuotaEditorDraft {
  preset: RemoteQuotaPreset;
  customGb: string;
  warnPercent: number;
  onExceed: RemoteQuotaExceedAction;
  compactBundles: boolean;
  keepRecentBundles: number;
  pruneOrphanBlobs: boolean;
  evictOldestBlobs: boolean;
  maxAgeDays: string;
  targetPercent: number;
}

export function quotaPolicyToDraft(
  policy: RemoteQuotaPolicy | undefined | null,
  defaultFreePreset: boolean | "r2-free" | "gdrive-free" = false,
): QuotaEditorDraft {
  const p = policy ?? {};
  const fallbackPreset: RemoteQuotaPreset | null =
    defaultFreePreset === true
      ? "r2-free"
      : defaultFreePreset === false
        ? null
        : defaultFreePreset;

  const preset: RemoteQuotaPreset =
    p.preset === "r2-free" ||
    p.preset === "gdrive-free" ||
    p.preset === "custom" ||
    p.preset === "unlimited"
      ? p.preset
      : typeof p.maxBytes === "number" && p.maxBytes > 0
        ? p.maxBytes === CLOUDFLARE_R2_SAFE_CAP_BYTES && fallbackPreset === "r2-free"
          ? "r2-free"
          : p.maxBytes === GOOGLE_DRIVE_SAFE_CAP_BYTES && fallbackPreset === "gdrive-free"
            ? "gdrive-free"
            : "custom"
        : fallbackPreset ?? "unlimited";

  const defaultGb = fallbackPreset === "gdrive-free" || preset === "gdrive-free" ? 14 : 9.5;
  const customGbNum =
    typeof p.maxBytes === "number" && p.maxBytes > 0
      ? p.maxBytes / DECIMAL_GB_BYTES
      : defaultGb;

  const r = p.rotate ?? {};
  return {
    preset,
    customGb: trimFixed(customGbNum, 2),
    warnPercent: clampInt(p.warnPercent ?? 80, 10, 99),
    onExceed: p.onExceed ?? "rotate",
    compactBundles: r.compactBundles ?? true,
    keepRecentBundles: clampInt(r.keepRecentBundles ?? 2, 1, 50),
    pruneOrphanBlobs: r.pruneOrphanBlobs ?? true,
    evictOldestBlobs: r.evictOldestBlobs ?? false,
    maxAgeDays:
      typeof r.maxAgeDays === "number" && r.maxAgeDays > 0 ? String(Math.round(r.maxAgeDays)) : "",
    targetPercent: clampInt(r.targetPercent ?? 80, 20, 95),
  };
}

export function draftToQuotaPolicy(draft: QuotaEditorDraft): RemoteQuotaPolicy {
  let maxBytes: number | null;
  if (draft.preset === "r2-free") {
    maxBytes = CLOUDFLARE_R2_SAFE_CAP_BYTES;
  } else if (draft.preset === "gdrive-free") {
    maxBytes = GOOGLE_DRIVE_SAFE_CAP_BYTES;
  } else if (draft.preset === "custom") {
    const parsedGb = Number(draft.customGb);
    const safeGb = Number.isFinite(parsedGb) && parsedGb > 0 ? parsedGb : 9.5;
    maxBytes = Math.max(1, Math.round(safeGb * DECIMAL_GB_BYTES));
  } else {
    maxBytes = null;
  }

  const parsedAge = draft.maxAgeDays.trim() ? Number(draft.maxAgeDays.trim()) : null;
  const maxAgeDays =
    parsedAge !== null && Number.isFinite(parsedAge) && parsedAge >= 1
      ? clampInt(parsedAge, 1, 3650)
      : null;

  return {
    preset: draft.preset,
    maxBytes,
    warnPercent: clampInt(draft.warnPercent, 10, 99),
    onExceed: draft.onExceed,
    rotate: {
      compactBundles: draft.compactBundles,
      keepRecentBundles: clampInt(draft.keepRecentBundles, 1, 50),
      pruneOrphanBlobs: draft.pruneOrphanBlobs,
      evictOldestBlobs: draft.evictOldestBlobs,
      ...(maxAgeDays !== null ? { maxAgeDays } : { maxAgeDays: null }),
      targetPercent: clampInt(draft.targetPercent, 20, 95),
    },
  };
}

export function clampInt(val: number, min: number, max: number): number {
  if (!Number.isFinite(val)) return min;
  return Math.min(max, Math.max(min, Math.round(val)));
}

// =============================================================================
// Zero-Reload In-Memory Remote Quota Cache (5-minute TTL across tab switches)
// =============================================================================

export const QUOTA_CACHE_TTL_MS = 5 * 60 * 1000;

export interface CachedQuotaEntry {
  report: RemoteQuotaReport;
  fetchedAt: number;
}

const remoteQuotaCache = new Map<string, CachedQuotaEntry>();

export function getCachedRemoteQuota(remoteName: string): CachedQuotaEntry | null {
  return remoteQuotaCache.get(remoteName) ?? null;
}

export function getCachedRemoteQuotasSnapshot(): Record<string, RemoteQuotaReport> {
  const out: Record<string, RemoteQuotaReport> = {};
  for (const [name, entry] of remoteQuotaCache.entries()) {
    out[name] = entry.report;
  }
  return out;
}

export function setCachedRemoteQuota(
  remoteName: string,
  report: RemoteQuotaReport,
  nowMs = Date.now(),
): void {
  remoteQuotaCache.set(remoteName, { report, fetchedAt: nowMs });
}

export function invalidateCachedRemoteQuota(remoteName?: string): void {
  if (remoteName) {
    remoteQuotaCache.delete(remoteName);
  } else {
    remoteQuotaCache.clear();
  }
}

export function isRemoteQuotaCacheFresh(
  remoteName: string,
  nowMs = Date.now(),
  ttlMs = QUOTA_CACHE_TTL_MS,
): boolean {
  const entry = remoteQuotaCache.get(remoteName);
  if (!entry) return false;
  return nowMs - entry.fetchedAt < ttlMs;
}

export function __resetQuotaCacheForTests(): void {
  remoteQuotaCache.clear();
}

export async function fetchRemoteQuotaCached(
  remoteName: string,
  fetcher: (
    name: string,
    options?: { forceRefresh?: boolean },
  ) => Promise<RemoteQuotaReport>,
  options?: { forceRefresh?: boolean; nowMs?: number; ttlMs?: number },
): Promise<{ report: RemoteQuotaReport; fromMemoryCache: boolean }> {
  const forceRefresh = Boolean(options?.forceRefresh);
  const nowMs = options?.nowMs ?? Date.now();
  const ttlMs = options?.ttlMs ?? QUOTA_CACHE_TTL_MS;
  const existing = remoteQuotaCache.get(remoteName);

  if (!forceRefresh && existing && nowMs - existing.fetchedAt < ttlMs) {
    return { report: existing.report, fromMemoryCache: true };
  }

  const report = await fetcher(remoteName, { forceRefresh });
  remoteQuotaCache.set(remoteName, { report, fetchedAt: nowMs });
  return { report, fromMemoryCache: false };
}
