//! Real provider storage quota policies, Google Drive tier resolution (15 GiB free vs
//! 2 TB / 30 TB paid vs unlimited Google Workspace), and human-readable byte formatting.

use crate::mode_a::layout::{CHUNKS_PREFIX, PACKFILES_PREFIX, PACKS_PREFIX};
use crate::{ObjectMeta, ProviderStorageQuota};
use serde::{Deserialize, Serialize};

/// Cloudflare R2 free-tier monthly storage allowance (10 GB SI).
pub const CLOUDFLARE_R2_FREE_STORAGE_BYTES: u64 = 10_000_000_000;
/// Recommended safe cap for Cloudflare R2 free tier (9.5 GB).
pub const CLOUDFLARE_R2_SAFE_CAP_BYTES: u64 = 9_500_000_000;
/// Cloudflare R2 free-tier Class A monthly operations allowance.
pub const CLOUDFLARE_R2_FREE_CLASS_A_OPS: u64 = 1_000_000;
/// Cloudflare R2 free-tier Class B monthly operations allowance.
pub const CLOUDFLARE_R2_FREE_CLASS_B_OPS: u64 = 10_000_000;

/// Google Drive consumer free-tier advertised storage (15 GB SI / 15 GiB = 16,106,127,360 B).
pub const GOOGLE_DRIVE_FREE_STORAGE_BYTES: u64 = 15_000_000_000;
/// Exact 15 GiB boundary (`15 * 1024^3 = 16,106,127,360` bytes) reported by Google Drive `about`.
pub const GOOGLE_DRIVE_FREE_STORAGE_GIB: u64 = 15 * 1024 * 1024 * 1024;
/// Recommended safe cap for Google Drive consumer free tier (14 GB).
pub const GOOGLE_DRIVE_SAFE_CAP_BYTES: u64 = 14_000_000_000;
/// Threshold above which a Google Drive `about.storageQuota.limit` indicates a paid plan
/// (e.g. 100 GB, 2 TB, 30 TB) rather than the 15 GiB free tier.
pub const GOOGLE_DRIVE_FREE_TIER_DETECT_MAX_BYTES: u64 = 16_500_000_000;

/// Named quota preset for a remote storage target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemoteQuotaPreset {
    #[default]
    Unlimited,
    R2Free,
    GdriveFree,
    Custom,
}

/// Action to take when remote storage usage exceeds `RemoteQuotaPolicy.max_bytes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QuotaExceedAction {
    #[default]
    Warn,
    PromptGc,
    Block,
}

/// Quota policy governing warning thresholds and capacity ceilings on a remote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteQuotaPolicy {
    pub preset: RemoteQuotaPreset,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    pub warn_percent: u8,
    pub on_exceed: QuotaExceedAction,
}

impl Default for RemoteQuotaPolicy {
    fn default() -> Self {
        Self::unlimited()
    }
}

impl RemoteQuotaPolicy {
    pub fn unlimited() -> Self {
        Self {
            preset: RemoteQuotaPreset::Unlimited,
            max_bytes: None,
            warn_percent: 80,
            on_exceed: QuotaExceedAction::Warn,
        }
    }

    pub fn r2_free() -> Self {
        Self {
            preset: RemoteQuotaPreset::R2Free,
            max_bytes: Some(CLOUDFLARE_R2_SAFE_CAP_BYTES),
            warn_percent: 80,
            on_exceed: QuotaExceedAction::PromptGc,
        }
    }

    pub fn gdrive_free() -> Self {
        Self {
            preset: RemoteQuotaPreset::GdriveFree,
            max_bytes: Some(GOOGLE_DRIVE_SAFE_CAP_BYTES),
            warn_percent: 80,
            on_exceed: QuotaExceedAction::PromptGc,
        }
    }

    pub fn custom(max_bytes: u64) -> Self {
        Self {
            preset: RemoteQuotaPreset::Custom,
            max_bytes: Some(max_bytes),
            warn_percent: 80,
            on_exceed: QuotaExceedAction::Warn,
        }
    }
}

/// Result of evaluating observed remote usage against a [`RemoteQuotaPolicy`] and optional
/// live [`ProviderStorageQuota`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaEvaluation {
    pub used_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_limit_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_percent: Option<f64>,
    pub over_warning: bool,
    pub over_cap: bool,
    pub unlimited: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_quota: Option<ProviderStorageQuota>,
}

/// Per-category byte and object-count breakdown computed from remote `v2/` object listings,
/// including Plan C `v2/packfiles/*.hpak` containers alongside legacy loose `.hpack`/`.hchk`
/// objects, `.hwal` segments, `.hepoch` baselines, and manifests.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteStorageBreakdown {
    pub total_used_bytes: u64,
    pub packs_bytes: u64,
    pub pack_count: u64,
    pub chunks_bytes: u64,
    pub chunk_count: u64,
    pub packfiles_bytes: u64,
    pub packfile_count: u64,
    pub wals_bytes: u64,
    pub wal_count: u64,
    pub epochs_bytes: u64,
    pub epoch_count: u64,
    pub manifest_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_object_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_object_at: Option<String>,
}

/// Combined remote storage breakdown and quota evaluation report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaReport {
    pub total_used_bytes: u64,
    pub packfiles_bytes: u64,
    pub packfile_count: u64,
    pub breakdown: RemoteStorageBreakdown,
    pub evaluation: QuotaEvaluation,
}

/// Classifies all objects under `v2/` into a [`RemoteStorageBreakdown`], counting
/// `v2/packfiles/` objects into `packfiles_bytes` & `packfile_count` and folding them into
/// `total_used_bytes`.
pub fn summarize_remote_storage(objects: &[ObjectMeta]) -> RemoteStorageBreakdown {
    let mut b = RemoteStorageBreakdown::default();
    for obj in objects {
        if let Some(ref lm) = obj.last_modified {
            if b.newest_object_at
                .as_deref()
                .is_none_or(|cur| lm.as_str() > cur)
            {
                b.newest_object_at = Some(lm.clone());
            }
            if b.oldest_object_at
                .as_deref()
                .is_none_or(|cur| lm.as_str() < cur)
            {
                b.oldest_object_at = Some(lm.clone());
            }
        }
        if obj.key.starts_with(PACKFILES_PREFIX)
            || obj.key.contains("/packfiles/")
            || obj.key.ends_with(".hpak")
        {
            b.packfiles_bytes = b.packfiles_bytes.saturating_add(obj.size_bytes);
            b.packfile_count += 1;
        } else if obj.key.starts_with(PACKS_PREFIX) || obj.key.contains("/objects/packs/") {
            b.packs_bytes = b.packs_bytes.saturating_add(obj.size_bytes);
            b.pack_count += 1;
        } else if obj.key.starts_with(CHUNKS_PREFIX) || obj.key.contains("/objects/chunks/") {
            b.chunks_bytes = b.chunks_bytes.saturating_add(obj.size_bytes);
            b.chunk_count += 1;
        } else if obj.key.ends_with(".hwal") {
            b.wals_bytes = b.wals_bytes.saturating_add(obj.size_bytes);
            b.wal_count += 1;
        } else if obj.key.ends_with(".hepoch") {
            b.epochs_bytes = b.epochs_bytes.saturating_add(obj.size_bytes);
            b.epoch_count += 1;
        } else {
            b.manifest_bytes = b.manifest_bytes.saturating_add(obj.size_bytes);
        }
    }
    b.total_used_bytes = b
        .packs_bytes
        .saturating_add(b.chunks_bytes)
        .saturating_add(b.packfiles_bytes)
        .saturating_add(b.wals_bytes)
        .saturating_add(b.epochs_bytes)
        .saturating_add(b.manifest_bytes);
    b
}

/// Summarizes remote object storage and evaluates it against `policy` and optional `provider_quota`.
pub fn build_quota_report(
    objects: &[ObjectMeta],
    policy: &RemoteQuotaPolicy,
    provider_quota: Option<&ProviderStorageQuota>,
) -> QuotaReport {
    let breakdown = summarize_remote_storage(objects);
    let evaluation = evaluate_quota(breakdown.total_used_bytes, policy, provider_quota);
    QuotaReport {
        total_used_bytes: breakdown.total_used_bytes,
        packfiles_bytes: breakdown.packfiles_bytes,
        packfile_count: breakdown.packfile_count,
        breakdown,
        evaluation,
    }
}

/// Returns `true` when a live Google Drive quota probe indicates a paid plan (> 15 GiB, e.g.
/// 100 GB / 2 TB / 30 TB) or an unlimited/pooled Google Workspace plan.
pub fn is_gdrive_paid_or_unlimited(provider_quota: &ProviderStorageQuota) -> bool {
    if provider_quota.unlimited {
        return true;
    }
    provider_quota
        .total_bytes
        .is_some_and(|total| total > GOOGLE_DRIVE_FREE_TIER_DETECT_MAX_BYTES)
}

/// Resolves the effective [`RemoteQuotaPolicy`] for a Google Drive remote, honoring:
/// 1. Explicit user `max_bytes` or `preset` overrides first.
/// 2. Live `provider_quota` from Google Drive `about` / `rclone about --json`:
///    - Unlimited Workspace (`unlimited == true`) -> `Unlimited` (`max_bytes: None`).
///    - Paid plan (`total_bytes > 15 GiB`, e.g. 2 TB / 30 TB) -> `Custom` with real `total_bytes`.
///    - Free tier (`total_bytes <= 15 GiB`) -> `GdriveFree` (`14 GB` safe cap).
/// 3. Transient probe failure (`None`) -> `Unlimited` (`on_exceed: Warn`) so paid/enterprise users
///    are never falsely trapped inside a 14 GB free-tier cap.
pub fn resolve_gdrive_quota_policy(
    explicit_preset: Option<RemoteQuotaPreset>,
    explicit_max_bytes: Option<u64>,
    provider_quota: Option<&ProviderStorageQuota>,
) -> RemoteQuotaPolicy {
    if let Some(max_bytes) = explicit_max_bytes {
        return RemoteQuotaPolicy {
            preset: explicit_preset.unwrap_or(RemoteQuotaPreset::Custom),
            max_bytes: Some(max_bytes),
            warn_percent: 80,
            on_exceed: QuotaExceedAction::PromptGc,
        };
    }

    if let Some(preset) = explicit_preset {
        return match preset {
            RemoteQuotaPreset::GdriveFree => RemoteQuotaPolicy::gdrive_free(),
            RemoteQuotaPreset::R2Free => RemoteQuotaPolicy::r2_free(),
            RemoteQuotaPreset::Unlimited => RemoteQuotaPolicy::unlimited(),
            RemoteQuotaPreset::Custom => RemoteQuotaPolicy {
                preset: RemoteQuotaPreset::Custom,
                max_bytes: provider_quota.and_then(|q| q.total_bytes),
                warn_percent: 80,
                on_exceed: QuotaExceedAction::Warn,
            },
        };
    }

    if let Some(pq) = provider_quota {
        if pq.unlimited {
            return RemoteQuotaPolicy::unlimited();
        }
        if let Some(total) = pq.total_bytes.filter(|&t| t > 0) {
            if total > GOOGLE_DRIVE_FREE_TIER_DETECT_MAX_BYTES {
                return RemoteQuotaPolicy {
                    preset: RemoteQuotaPreset::Custom,
                    max_bytes: Some(total),
                    warn_percent: 80,
                    on_exceed: QuotaExceedAction::Warn,
                };
            }
            return RemoteQuotaPolicy::gdrive_free();
        }
    }

    RemoteQuotaPolicy::unlimited()
}

/// Evaluates current vault usage against a [`RemoteQuotaPolicy`] and optional live provider quota.
///
/// Automatically elevates a stale `GdriveFree` default (14 GB) when the live `provider_quota`
/// reveals a paid (> 15 GiB, e.g. 2 TB / 30 TB) or unlimited Google Workspace plan.
pub fn evaluate_quota(
    used_bytes: u64,
    policy: &RemoteQuotaPolicy,
    provider_quota: Option<&ProviderStorageQuota>,
) -> QuotaEvaluation {
    let effective_policy = if policy.preset == RemoteQuotaPreset::GdriveFree
        && policy.max_bytes == Some(GOOGLE_DRIVE_SAFE_CAP_BYTES)
        && provider_quota.is_some_and(is_gdrive_paid_or_unlimited)
    {
        resolve_gdrive_quota_policy(None, None, provider_quota)
    } else {
        policy.clone()
    };

    let unlimited = effective_policy.preset == RemoteQuotaPreset::Unlimited
        && effective_policy.max_bytes.is_none()
        && provider_quota.is_none_or(|q| q.unlimited || q.total_bytes.is_none());

    let effective_limit_bytes = effective_policy
        .max_bytes
        .or_else(|| provider_quota.and_then(|q| q.total_bytes));

    let usage_percent = effective_limit_bytes
        .filter(|&lim| lim > 0)
        .map(|lim| (used_bytes as f64 / lim as f64) * 100.0);

    let over_cap = effective_policy
        .max_bytes
        .is_some_and(|cap| used_bytes > cap);
    let over_warning = usage_percent.is_some_and(|pct| pct >= f64::from(effective_policy.warn_percent));

    QuotaEvaluation {
        used_bytes,
        effective_limit_bytes,
        usage_percent,
        over_warning,
        over_cap,
        unlimited,
        provider_quota: provider_quota.cloned(),
    }
}

/// Formats a byte count using human-readable decimal SI units (`B`, `KB`, `MB`, `GB`, `TB`, `PB`),
/// cleanly formatting multi-terabyte plans such as 2 TB and 30 TB Google Drive storage.
pub fn format_bytes_human(bytes: u64) -> String {
    const KB: f64 = 1_000.0;
    const MB: f64 = 1_000_000.0;
    const GB: f64 = 1_000_000_000.0;
    const TB: f64 = 1_000_000_000_000.0;
    const PB: f64 = 1_000_000_000_000_000.0;

    let v = bytes as f64;
    if bytes < 1_000 {
        format!("{bytes} B")
    } else if bytes < 1_000_000 {
        format!("{:.1} KB", v / KB)
    } else if bytes < 1_000_000_000 {
        format!("{:.2} MB", v / MB)
    } else if bytes < 1_000_000_000_000 {
        format!("{:.2} GB", v / GB)
    } else if bytes < 1_000_000_000_000_000 {
        format!("{:.2} TB", v / TB)
    } else {
        format!("{:.2} PB", v / PB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_gdrive_free_paid_and_unlimited_plans() {
        // 15 GiB consumer free tier -> gdrive-free (14 GB safe cap)
        let free_q = ProviderStorageQuota {
            total_bytes: Some(GOOGLE_DRIVE_FREE_STORAGE_GIB),
            used_bytes: Some(2_000_000_000),
            free_bytes: Some(GOOGLE_DRIVE_FREE_STORAGE_GIB - 2_000_000_000),
            trashed_bytes: Some(0),
            unlimited: false,
            source: "gdrive-about".to_string(),
        };
        let free_pol = resolve_gdrive_quota_policy(None, None, Some(&free_q));
        assert_eq!(free_pol.preset, RemoteQuotaPreset::GdriveFree);
        assert_eq!(free_pol.max_bytes, Some(GOOGLE_DRIVE_SAFE_CAP_BYTES));

        // 2 TB paid Google One plan -> Custom(2 TB)
        let two_tb = 2_199_023_255_552u64;
        let paid_2tb = ProviderStorageQuota {
            total_bytes: Some(two_tb),
            used_bytes: Some(500_000_000_000),
            free_bytes: Some(two_tb - 500_000_000_000),
            trashed_bytes: None,
            unlimited: false,
            source: "gdrive-about".to_string(),
        };
        let pol_2tb = resolve_gdrive_quota_policy(None, None, Some(&paid_2tb));
        assert_eq!(pol_2tb.preset, RemoteQuotaPreset::Custom);
        assert_eq!(pol_2tb.max_bytes, Some(two_tb));

        // 30 TB paid Google Workspace / Enterprise plan -> Custom(30 TB)
        let thirty_tb = 32_985_348_833_280u64;
        let paid_30tb = ProviderStorageQuota {
            total_bytes: Some(thirty_tb),
            used_bytes: Some(1_000_000_000_000),
            free_bytes: Some(thirty_tb - 1_000_000_000_000),
            trashed_bytes: Some(12_345),
            unlimited: false,
            source: "gdrive-about".to_string(),
        };
        let pol_30tb = resolve_gdrive_quota_policy(None, None, Some(&paid_30tb));
        assert_eq!(pol_30tb.preset, RemoteQuotaPreset::Custom);
        assert_eq!(pol_30tb.max_bytes, Some(thirty_tb));

        // Stale gdrive-free policy auto-elevates to real 30 TB plan during evaluation
        let eval = evaluate_quota(
            50_000_000_000,
            &RemoteQuotaPolicy::gdrive_free(),
            Some(&paid_30tb),
        );
        assert!(!eval.over_cap);
        assert_eq!(eval.effective_limit_bytes, Some(thirty_tb));

        // Unlimited Workspace (limit omitted) -> Unlimited
        let ws_unlimited = ProviderStorageQuota {
            total_bytes: None,
            used_bytes: Some(4_500_000_000_000),
            free_bytes: None,
            trashed_bytes: None,
            unlimited: true,
            source: "gdrive-about".to_string(),
        };
        let pol_ws = resolve_gdrive_quota_policy(None, None, Some(&ws_unlimited));
        assert_eq!(pol_ws.preset, RemoteQuotaPreset::Unlimited);
        assert_eq!(pol_ws.max_bytes, None);

        // Probe failure (None) -> never traps paid users in 14 GB
        let pol_fallback = resolve_gdrive_quota_policy(None, None, None);
        assert_eq!(pol_fallback.preset, RemoteQuotaPreset::Unlimited);
        assert_eq!(pol_fallback.max_bytes, None);
    }

    #[test]
    fn formats_bytes_human_up_to_tb_and_pb() {
        assert_eq!(format_bytes_human(0), "0 B");
        assert_eq!(format_bytes_human(512), "512 B");
        assert_eq!(format_bytes_human(1_500), "1.5 KB");
        assert_eq!(format_bytes_human(25_500_000), "25.50 MB");
        assert_eq!(format_bytes_human(15_000_000_000), "15.00 GB");
        assert_eq!(format_bytes_human(2_000_000_000_000), "2.00 TB");
        assert_eq!(format_bytes_human(30_000_000_000_000), "30.00 TB");
        assert_eq!(format_bytes_human(32_985_348_833_280), "32.99 TB");
        assert_eq!(format_bytes_human(1_250_000_000_000_000), "1.25 PB");
    }

    #[test]
    fn summarizes_packfiles_and_legacy_objects_into_quota_report() {
        let objects = vec![
            ObjectMeta {
                key: "v2/vault.json".to_string(),
                size_bytes: 256,
                etag: None,
                last_modified: Some("2026-12-01T00:00:00Z".to_string()),
            },
            ObjectMeta {
                key: "v2/objects/packs/ab/ab12.hpack".to_string(),
                size_bytes: 2_000,
                etag: None,
                last_modified: Some("2026-12-02T00:00:00Z".to_string()),
            },
            ObjectMeta {
                key: "v2/objects/chunks/cd/cd34.hchk".to_string(),
                size_bytes: 8_000,
                etag: None,
                last_modified: Some("2026-12-02T01:00:00Z".to_string()),
            },
            ObjectMeta {
                key: "v2/packfiles/mac-1/text-0001-abcdef0123456789.hpak".to_string(),
                size_bytes: 4_500_000,
                etag: None,
                last_modified: Some("2026-12-03T10:00:00Z".to_string()),
            },
            ObjectMeta {
                key: "v2/packfiles/mac-1/mirror-0001-1234567890abcdef.hpak".to_string(),
                size_bytes: 12_000_000,
                etag: None,
                last_modified: Some("2026-12-03T10:05:00Z".to_string()),
            },
            ObjectMeta {
                key: "v2/writers/mac-1/wal/0001-u.hwal".to_string(),
                size_bytes: 1_500,
                etag: None,
                last_modified: Some("2026-12-03T10:06:00Z".to_string()),
            },
            ObjectMeta {
                key: "v2/epochs/0000000000000001-0001-deadbeef.hepoch".to_string(),
                size_bytes: 5_000,
                etag: None,
                last_modified: Some("2026-12-04T00:00:00Z".to_string()),
            },
        ];

        let report = build_quota_report(&objects, &RemoteQuotaPolicy::r2_free(), None);
        assert_eq!(report.packfile_count, 2);
        assert_eq!(report.packfiles_bytes, 16_500_000);
        assert_eq!(report.breakdown.packfile_count, 2);
        assert_eq!(report.breakdown.packfiles_bytes, 16_500_000);
        assert_eq!(report.breakdown.pack_count, 1);
        assert_eq!(report.breakdown.packs_bytes, 2_000);
        assert_eq!(report.breakdown.chunk_count, 1);
        assert_eq!(report.breakdown.chunks_bytes, 8_000);
        assert_eq!(report.breakdown.wal_count, 1);
        assert_eq!(report.breakdown.wals_bytes, 1_500);
        assert_eq!(report.breakdown.epoch_count, 1);
        assert_eq!(report.breakdown.epochs_bytes, 5_000);
        assert_eq!(report.breakdown.manifest_bytes, 256);
        assert_eq!(report.total_used_bytes, 16_516_756);
        assert_eq!(report.evaluation.used_bytes, 16_516_756);
        assert_eq!(
            report.breakdown.oldest_object_at.as_deref(),
            Some("2026-12-01T00:00:00Z")
        );
        assert_eq!(
            report.breakdown.newest_object_at.as_deref(),
            Some("2026-12-04T00:00:00Z")
        );

        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["packfilesBytes"], 16_500_000);
        assert_eq!(json["packfileCount"], 2);
        assert_eq!(json["totalUsedBytes"], 16_516_756);
    }
}
