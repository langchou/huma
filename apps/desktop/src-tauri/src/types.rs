use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// 3.1 App, Overview & Config
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppBootstrap {
    pub initialized: bool,
    pub huma_home: String,
    pub repo_dir: String,
    pub app_version: String,
    pub cli_version: Option<String>,
    pub platform: String,
    pub arch: String,
    pub locale: String,
    pub saved_language: Option<String>,
    pub close_to_tray: bool,
    pub onboarding_completed: bool,
    pub v2_engine: bool,
    pub v1_repo_exists: bool,
    pub v2_migrated: bool,
    pub migration_prompt_needed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitHumaResponse {
    pub already_initialized: bool,
    pub config: Value,
    pub head_commit: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusResponse {
    pub huma_home: String,
    pub device_id: String,
    pub branch: Option<String>,
    pub head_commit: Option<String>,
    pub head_short_sha: Option<String>,
    pub is_clean: bool,
    pub total_projects: u64,
    pub total_sessions: u64,
    pub pending_files_count: u64,
    pub detected_harnesses: Value,
    pub live_sessions_count: u64,
}

/// Serde helper that distinguishes omitted field (`None`) from explicit `null` (`Some(None)`).
fn deserialize_optional_nullable<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigPatch {
    pub device_name: Option<String>,
    pub default_branch: Option<String>,
    pub auto_sync: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable")]
    pub default_remote: Option<Option<String>>,
    pub update: Option<Value>,
    pub close_to_tray: Option<bool>,
    pub daemon_user_stopped: Option<bool>,
    pub idle_seconds: Option<u64>,
    pub interval_seconds: Option<u64>,
    #[serde(rename = "resourceProfile")]
    pub resource_profile: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopPrefs {
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    #[serde(default)]
    pub daemon_user_stopped: bool,
    #[serde(default)]
    pub language_fallback: Option<String>,
    #[serde(default)]
    pub onboarding_completed: bool,
}

fn default_true() -> bool {
    true
}

impl Default for DesktopPrefs {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            daemon_user_stopped: false,
            language_fallback: None,
            onboarding_completed: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetLanguageResponse {
    pub locale: String,
    pub saved_language: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AutoMirrorMode {
    #[default]
    Off,
    SameHarness,
    CrossAgent,
}

impl AutoMirrorMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::SameHarness => "same-harness",
            Self::CrossAgent => "cross-agent",
        }
    }

    pub fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "same-harness" => Some(Self::SameHarness),
            "cross-agent" => Some(Self::CrossAgent),
            _ => None,
        }
    }
}

impl std::str::FromStr for AutoMirrorMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| {
            format!(
                "Unsupported autoMirrorMode \"{s}\". Expected \"off\", \"same-harness\", or \"cross-agent\"."
            )
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessDetectionItem {
    pub harness: String,
    pub display_name: String,
    pub detected: bool,
    pub enabled: bool,
    pub data_dir: Option<String>,
    #[serde(default)]
    pub auto_mirror: bool,
    #[serde(default)]
    pub auto_mirror_mode: AutoMirrorMode,
    #[serde(default)]
    pub supports_cross_agent_mirror: bool,
    #[serde(default)]
    pub supports_native_auto_mirror: bool,
    #[serde(default)]
    pub pending_antigravity_restart: bool,
    #[serde(default)]
    pub mirrored_sessions_count: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AutoMirrorRunReport {
    pub mirrored_count: usize,
    pub skipped_count: usize,
    pub failed_count: usize,
    pub by_harness: HashMap<String, usize>,
    #[serde(default)]
    pub pending_antigravity_restart: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AutoMirrorProgressEvent {
    pub harness: String,
    pub completed: usize,
    pub total: usize,
    pub mirrored: usize,
    pub active: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ClearAutoMirrorReport {
    pub harness: String,
    pub removed_count: usize,
    pub kept_modified_count: usize,
    pub freed_bytes: u64,
    pub antigravity_running: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectHarnessesResponse {
    pub harnesses: Vec<HarnessDetectionItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupAntigravityResponse {
    pub action: String,
    pub skill_path: String,
}

// ---------------------------------------------------------------------------
// 3.2 Daemon & Autostart
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStatusReport {
    pub running: bool,
    pub stale_pid_cleaned: bool,
    pub pid: Option<u32>,
    pub state: Option<Value>,
    pub log_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStopResponse {
    pub stopped: bool,
    pub was_running: bool,
    pub pid: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonControlResponse {
    pub running: bool,
    pub pid: Option<u32>,
    pub paused: bool,
    pub state: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UploadProgressReport {
    pub remote_name: String,
    pub stage: String,
    pub completed_objects: usize,
    pub total_objects: usize,
    pub completed_bytes: u64,
    pub total_bytes: u64,
    pub completed_events: usize,
    pub total_events: usize,
    pub wave_index: usize,
    pub total_waves: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl From<huma_storage::mode_a::PushProgress> for UploadProgressReport {
    fn from(progress: huma_storage::mode_a::PushProgress) -> Self {
        Self {
            remote_name: progress.remote_name,
            stage: progress.stage,
            completed_objects: progress.completed_objects,
            total_objects: progress.total_objects,
            completed_bytes: progress.completed_bytes,
            total_bytes: progress.total_bytes,
            completed_events: progress.completed_events,
            total_events: progress.total_events,
            wave_index: progress.wave_index,
            total_waves: progress.total_waves,
            detail: progress.detail,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PullProgressReport {
    pub remote_name: String,
    pub stage: String,
    pub completed_waves: usize,
    pub total_waves: usize,
    pub completed_objects: usize,
    pub total_objects: usize,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub pulled_events: usize,
    pub pulled_sessions: usize,
    pub pulled_turns: usize,
    pub remote_devices: usize,
}

impl PullProgressReport {
    pub fn from_storage(
        remote_name: impl Into<String>,
        progress: huma_storage::PullProgress,
    ) -> Self {
        Self {
            remote_name: remote_name.into(),
            stage: progress.stage,
            completed_waves: progress.completed_waves,
            total_waves: progress.total_waves,
            completed_objects: progress.completed_objects,
            total_objects: progress.total_objects,
            downloaded_bytes: progress.downloaded_bytes,
            total_bytes: progress.total_bytes,
            pulled_events: progress.pulled_events,
            pulled_sessions: progress.pulled_sessions,
            pulled_turns: progress.pulled_turns,
            remote_devices: progress.remote_devices,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStateFile {
    pub status: String,
    pub pid: Option<u32>,
    pub started_at: Option<String>,
    pub stopped_at: Option<String>,
    pub interval_ms: u64,
    pub remote_name: Option<String>,
    pub auto_push: bool,
    pub total_ticks: u64,
    pub total_commits: u64,
    pub total_syncs: u64,
    pub last_tick_at: Option<String>,
    pub last_sync: Option<Value>,
    pub last_error: Option<String>,
    pub phase: String,
    pub paused: bool,
    pub idle_seconds: u64,
    pub pending_upload: bool,
    pub pending_upload_commits: u64,
    #[serde(default)]
    pub pending_upload_sessions: u64,
    pub last_activity_at: Option<String>,
    pub last_upload_at: Option<String>,
    pub tracked_sessions_count: u64,
    pub last_sync_now_nonce: Option<String>,
    #[serde(default)]
    pub upload_progress: Option<UploadProgressReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_progress: Option<PullProgressReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_pull_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_pull_sessions: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_pull_turns: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_sessions_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_devices_count: Option<usize>,
    #[serde(default)]
    pub active_remote: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonSyncNowResponse {
    pub mode: String,
    pub triggered: bool,
    pub completed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub already_in_progress: Option<bool>,
    pub pid: Option<u32>,
    pub summary: Option<Value>,
    pub state: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSyncResult {
    pub remote: String,
    pub branch: String,
    pub pulled: bool,
    pub pushed: bool,
    pub diverged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub already_in_progress: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_snapshot: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonLogsResponse {
    pub log_path: String,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutostartStatusResponse {
    pub app_autostart_enabled: bool,
    pub daemon_launch_agent_supported: bool,
    pub daemon_launch_agent_installed: bool,
    pub daemon_launch_agent_loaded: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetAutostartResponse {
    pub enabled: bool,
}

// ---------------------------------------------------------------------------
// 3.3 Sessions & Checkout
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    pub meta: Value,
    pub session_count: usize,
    pub local_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListSessionsResponse {
    pub projects: Vec<ProjectSummary>,
    pub sessions: Vec<Value>,
    pub live_sessions: Vec<Value>,
    pub untracked_live_sessions: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionHeadSummary {
    pub head_id: String,
    pub session_id: String,
    pub owner_device_id: String,
    pub harness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_snapshot_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tip_turn_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forked_from_head_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forked_from_turn_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fork_reason: Option<String>,
    pub status: String,
    pub turn_count: u64,
    pub artifact_count: u64,
    pub has_native_mirror: bool,
    pub native_mirror_hydrated: bool,
    pub native_mirror_redacted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_turn_at: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DlpAuditEventItem {
    pub id: String,
    pub session_id: String,
    pub head_id: String,
    pub target_kind: String,
    pub target_ref: String,
    pub rule_id: String,
    pub action_taken: String,
    pub match_count: u32,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionArtifactEntry {
    pub relative_name: String,
    pub is_blob_pointer: bool,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hydrated: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dlp_status: Option<String>,
    #[serde(default, rename = "isNativeMirror")]
    pub is_native_mirror: bool,
    #[serde(default, rename = "dlpRedacted")]
    pub dlp_redacted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDetailResponse {
    pub project_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_head_id: Option<String>,
    #[serde(default)]
    pub heads: Vec<SessionHeadSummary>,
    #[serde(default)]
    pub dlp_audit_events: Vec<DlpAuditEventItem>,
    pub meta: Value,
    pub turns: Vec<Value>,
    pub artifacts: Vec<SessionArtifactEntry>,
    pub context: String,
    pub merges: Vec<Value>,
    pub commits: Vec<GitLogEntry>,
}

// ---------------------------------------------------------------------------
// 3.4 Git GUI — History, Branches, Commit Detail, Diff & Operations
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LocalBranchRef {
    pub name: String,
    pub is_current: bool,
    pub commit_sha: String,
    pub short_sha: String,
    pub subject: String,
    pub committed_at: String,
    pub is_device_branch: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahead: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteBranchRef {
    pub remote: String,
    pub name: String,
    pub full_name: String,
    pub commit_sha: String,
    pub short_sha: String,
    pub subject: String,
    pub committed_at: String,
    pub is_device_branch: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointRef {
    pub name: String,
    pub tag_name: String,
    pub commit_sha: String,
    pub short_sha: String,
    pub subject: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitRefsResponse {
    pub head_branch: Option<String>,
    pub head_commit: Option<String>,
    pub is_clean: bool,
    pub local_branches: Vec<LocalBranchRef>,
    pub remote_branches: Vec<RemoteBranchRef>,
    pub checkpoints: Vec<CheckpointRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitLogEntry {
    pub sha: String,
    pub short_sha: String,
    pub parents: Vec<String>,
    pub refs: Vec<String>,
    pub branches: Vec<String>,
    pub checkpoints: Vec<String>,
    pub author_name: String,
    pub author_email: String,
    pub authored_at: String,
    pub subject: String,
    pub body: String,
    pub trailers: HashMap<String, String>,
    pub projects_touched: Vec<String>,
    pub sessions_touched: Vec<String>,
    pub files_count: u64,
    pub insertions: u64,
    pub deletions: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitLogResponse {
    pub entries: Vec<GitLogEntry>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CommitFileStat {
    pub status: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub insertions: u64,
    pub deletions: u64,
    pub binary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitCommitDetailResponse {
    pub commit: GitLogEntry,
    pub files: Vec<CommitFileStat>,
    pub raw_diff: String,
    pub semantic_diff: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteBranchResponse {
    pub deleted: String,
}

// ---------------------------------------------------------------------------
// 3.5 Remotes / Upload Destinations & E2EE
// ---------------------------------------------------------------------------

pub const CLOUDFLARE_R2_FREE_STORAGE_BYTES: u64 = 10_000_000_000;
pub const CLOUDFLARE_R2_SAFE_CAP_BYTES: u64 = 9_500_000_000;
pub const GOOGLE_DRIVE_FREE_STORAGE_BYTES: u64 = 15_000_000_000;
pub const GOOGLE_DRIVE_SAFE_CAP_BYTES: u64 = 14_000_000_000;

/// Accepts `null`, non-negative integer, or finite non-negative float (rounded to `u64`)
/// so any pre-existing fractional percentage written to `config.json` remains backward-compatible.
fn deserialize_opt_u64_rounded<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct OptU64RoundedVisitor;

    impl<'de> serde::de::Visitor<'de> for OptU64RoundedVisitor {
        type Value = Option<u64>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("null, a non-negative integer, or a finite non-negative number")
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_any(self)
        }

        fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
            Ok(Some(v))
        }

        fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            if v < 0 {
                return Err(E::custom(format!("expected non-negative number, got {v}")));
            }
            Ok(Some(v as u64))
        }

        fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            if !v.is_finite() || v < 0.0 || v > (u64::MAX as f64) {
                return Err(E::custom(format!(
                    "expected finite non-negative number, got {v}"
                )));
            }
            Ok(Some(v.round() as u64))
        }
    }

    deserializer.deserialize_option(OptU64RoundedVisitor)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteRotatePolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_bundles: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_recent_bundles: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prune_orphan_blobs: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evict_oldest_blobs: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_days: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_u64_rounded"
    )]
    pub target_percent: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteQuotaPolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>, // "r2-free" | "gdrive-free" | "custom" | "unlimited"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_u64_rounded"
    )]
    pub warn_percent: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_exceed: Option<String>, // "rotate" | "block" | "warn"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotate: Option<RemoteRotatePolicy>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteFreeTierInfo {
    pub provider: String,
    pub storage_limit_bytes: u64,
    pub safe_recommended_cap_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class_a_limit_monthly: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class_b_limit_monthly: Option<u64>,
    pub usage_percent: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderStorageQuota {
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trashed_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlimited: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteQuotaReport {
    pub remote_name: String,
    pub remote_url: String,
    pub kind: String,
    pub supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub measured_at: String,
    #[serde(default)]
    pub manifest_generation: u64,
    #[serde(default)]
    pub total_used_bytes: u64,
    #[serde(default)]
    pub bundles_bytes: u64,
    #[serde(default)]
    pub bundle_count: u64,
    #[serde(default)]
    pub active_bundles_bytes: u64,
    #[serde(default)]
    pub superseded_bundles_bytes: u64,
    #[serde(default)]
    pub superseded_bundle_count: u64,
    #[serde(default)]
    pub blobs_bytes: u64,
    #[serde(default)]
    pub blob_count: u64,
    #[serde(default)]
    pub referenced_blobs_bytes: u64,
    #[serde(default)]
    pub orphan_blobs_bytes: u64,
    #[serde(default)]
    pub orphan_blob_count: u64,
    #[serde(default)]
    pub manifest_bytes: u64,
    #[serde(default)]
    pub reclaimable_bytes: u64,
    #[serde(default)]
    pub active_ref_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_blob_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_bundle_at: Option<String>,
    #[serde(default)]
    pub free_tier: Option<RemoteFreeTierInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_total_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_used_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_free_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_unlimited: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_quota: Option<ProviderStorageQuota>,
    #[serde(default)]
    pub policy: RemoteQuotaPolicy,
    #[serde(default)]
    pub cap_usage_percent: Option<f64>,
    #[serde(default)]
    pub over_warning: bool,
    #[serde(default)]
    pub over_cap: bool,
    #[serde(default)]
    pub unfetched_refs: Vec<String>,
    // v2 Mode A object breakdown & Plan C HPAK1 packfile stats
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packs_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunks_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wals_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epochs_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wal_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packfiles_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packfile_count: Option<u64>,
    // Persistent disk quota cache metadata
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_cache: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteRotateResult {
    pub remote_name: String,
    pub dry_run: bool,
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub freed_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_bundle_key: Option<String>,
    pub bundles_removed: u64,
    pub bundles_freed_bytes: u64,
    pub orphan_blobs_removed: u64,
    pub orphan_blobs_freed_bytes: u64,
    pub evicted_blobs_removed: u64,
    pub evicted_blobs_freed_bytes: u64,
    #[serde(default)]
    pub skipped_unfetched_refs: Vec<String>,
    pub quota_after: RemoteQuotaReport,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConfiguredRemote {
    pub name: String,
    pub url: String,
    pub kind: String,
    pub provider_hint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub has_stored_credentials: bool,
    pub has_encryption_passphrase: bool,
    pub is_default: bool,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<RemoteQuotaPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hydration_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enc_tier: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListRemotesResponse {
    pub default_remote: Option<String>,
    pub remotes: Vec<ConfiguredRemote>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveRemoteResponse {
    pub removed: String,
    pub next_default: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetDefaultRemoteResponse {
    pub default_remote: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyRemoteResponse {
    pub remote: String,
    pub kind: String,
    pub url: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearRemoteCredentialsResponse {
    pub remote: String,
    pub removed_credentials: bool,
    pub removed_passphrase: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertRemoteInput {
    pub name: String,
    pub mode: String,
    pub provider: String,
    pub url: String,
    #[serde(default)]
    pub set_as_default: Option<bool>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub access_key_id: Option<String>,
    #[serde(default)]
    pub secret_access_key: Option<String>,
    #[serde(default)]
    pub session_token: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub account_email: Option<String>,
    #[serde(default)]
    pub root_folder_id: Option<String>,
    #[serde(default)]
    pub encryption_passphrase: Option<String>,
    #[serde(default)]
    pub clear_encryption: Option<bool>,
    #[serde(default)]
    pub init_local_bare_repo: Option<bool>,
    #[serde(default)]
    pub quota: Option<RemoteQuotaPolicy>,
    #[serde(default)]
    pub hydration_mode: Option<String>,
    #[serde(default)]
    pub enc_tier: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MountCloudflareOauthResponse {
    pub bucket: String,
    pub bucket_created: bool,
    pub authenticated_via_browser: bool,
    pub remote: ConfiguredRemote,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MountGoogleDriveOauthInput {
    pub remote_name: Option<String>,
    pub folder: Option<String>,
    pub app_data: Option<bool>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub relogin: Option<bool>,
    pub passphrase: Option<String>,
    pub apply_free_tier_cap: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MountGoogleDriveOauthResponse {
    pub remote: ConfiguredRemote,
    pub folder: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_email: Option<String>,
    pub authenticated_via_browser: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolAvailabilityResponse {
    pub git: bool,
    pub huma_cli: bool,
    pub huma_cli_path: Option<String>,
    pub wrangler: bool,
    pub rclone: bool,
    pub gdrive_oauth_ready: bool,
}

// ---------------------------------------------------------------------------
// 3.6 Updates & System Utilities
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum UpdatePhase {
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Reconnecting,
    Verifying,
    Unpacking,
    ReadyToRestart,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AggregatedChangelogItem {
    pub text: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AggregatedChangelogSection {
    pub title: String,
    pub items: Vec<AggregatedChangelogItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopUpdateState {
    pub phase: UpdatePhase,
    pub current_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub localized_notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_downloaded: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_per_second: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_checked_at: Option<String>,
    pub snoozed_until: Option<String>,
    pub skipped_version: Option<String>,
    pub can_self_update: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stuck_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    // Multi-version changelog aggregation (Magpie-grade)
    pub stacked_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_new_version: Option<String>,
    pub aggregated_sections: Vec<AggregatedChangelogSection>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateLaunchResponse {
    pub launched: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickDirectoryResponse {
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OkResponse {
    pub ok: bool,
}

// ---------------------------------------------------------------------------
// 3.7 Tauri Push Events
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitOperationStatusEvent {
    pub op: String,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SyncPulledEvent {
    pub remote_name: String,
    pub pulled_sessions: usize,
    pub pulled_turns: usize,
    pub completed_waves: usize,
    pub total_waves: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NavigateEvent {
    pub view: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_update_modal: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
}

// ---------------------------------------------------------------------------
// 3.8 Permissions & First-Run Onboarding
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PermissionGrantState {
    Granted,
    NotGranted,
    NotApplicable,
}

impl PermissionGrantState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::NotGranted => "not_granted",
            Self::NotApplicable => "not_applicable",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PermissionPane {
    FullDiskAccess,
    LoginItems,
    PrivacySecurity,
}

impl PermissionPane {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FullDiskAccess => "fullDiskAccess",
            Self::LoginItems => "loginItems",
            Self::PrivacySecurity => "privacySecurity",
        }
    }

    pub fn macos_settings_url(self) -> &'static str {
        match self {
            Self::FullDiskAccess => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"
            }
            Self::LoginItems => {
                "x-apple.systempreferences:com.apple.LoginItems-Settings.extension"
            }
            Self::PrivacySecurity => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy"
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryAccessEntry {
    pub id: String,
    pub label: String,
    pub path: String,
    pub status: String, // "readable" | "permission_denied" | "not_found"
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PermissionsStatusReport {
    pub platform: String, // "macos" | "windows" | "linux"
    pub onboarding_completed: bool,
    pub full_disk_access: String, // "granted" | "not_granted" | "not_applicable"
    pub login_item_enabled: bool,
    pub any_directory_denied: bool,
    pub directories: Vec<DirectoryAccessEntry>,
    pub requested_auxiliary_permissions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OpenPermissionSettingsResponse {
    pub opened: bool,
    pub pane: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CompleteOnboardingResponse {
    pub onboarding_completed: bool,
    pub initialized: bool,
    pub daemon_started: bool,
    pub autostart_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResetOnboardingResponse {
    pub onboarding_completed: bool,
}

// ---------------------------------------------------------------------------
// 3.9 Desktop Self-Uninstall
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct UninstallOptions {
    pub remove_cli: bool,
    pub purge_data: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UninstallPlanItem {
    pub kind: String,
    pub label: String,
    pub path: String,
    pub exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UninstallPreviewResponse {
    pub items: Vec<UninstallPlanItem>,
    pub app_bundle_path: Option<String>,
    pub huma_home: String,
    pub data_size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UninstallExecuteResponse {
    pub started: bool,
    pub removed_immediately: Vec<String>,
    pub scheduled_for_exit: Vec<String>,
}

// ---------------------------------------------------------------------------
// 3.10 Huma v2 Pure-Rust Engine IPC DTOs (#47)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HydrateHeadResult {
    pub session_id: String,
    pub head_id: String,
    pub chunks_downloaded: usize,
    pub bytes_downloaded: u64,
    pub hydrated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SynthesizeHeadsResult {
    pub session_id: String,
    pub new_head_id: String,
    pub turn_hash: String,
    pub snapshot_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SearchSessionHit {
    pub session_id: String,
    pub project_fingerprint: String,
    pub title: String,
    pub display_slug: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SearchTurnHit {
    pub turn_hash: String,
    pub session_id: String,
    pub role: String,
    pub snippet: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SearchSessionsResult {
    pub query: String,
    pub duration_ms: u64,
    pub session_hits: Vec<SearchSessionHit>,
    pub turn_hits: Vec<SearchTurnHit>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct V1MigrationReport {
    pub projects_migrated: u64,
    pub sessions_migrated: u64,
    pub heads_migrated: u64,
    pub turns_migrated: u64,
    pub artifacts_migrated: u64,
    pub missing_blobs_count: u64,
    pub v1_untouched: bool,
    pub migrated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct V1MigrationStatus {
    pub v1_repo_exists: bool,
    pub v1_home_path: String,
    pub v2_home_path: String,
    pub migrated: bool,
    pub report: Option<V1MigrationReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExportGitLayoutResult {
    pub out_dir: String,
    pub projects_exported: usize,
    pub sessions_exported: usize,
    pub heads_exported: usize,
    pub turns_exported: usize,
    pub artifacts_exported: usize,
    pub skipped_unhydrated: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CompactRemoteResult {
    pub dry_run: bool,
    pub epoch_id: Option<String>,
    pub wal_segments_compacted: usize,
    pub events_compacted: usize,
    pub bytes_written: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GcRemoteResult {
    pub dry_run: bool,
    pub wals_deleted: usize,
    pub chunks_deleted: usize,
    pub bytes_reclaimed: u64,
    pub skipped_within_grace: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LocalCoalesceResult {
    pub dry_run: bool,
    pub snapshots_removed: u64,
    pub identical_snapshots_removed: u64,
    pub outbox_events_pruned: u64,
    pub orphan_packs_removed: u64,
    pub orphan_chunks_removed: u64,
    pub bytes_reclaimed: u64,
}

impl From<huma_core::LocalCoalesceReport> for LocalCoalesceResult {
    fn from(r: huma_core::LocalCoalesceReport) -> Self {
        Self {
            dry_run: r.dry_run,
            snapshots_removed: r.snapshots_removed,
            identical_snapshots_removed: r.identical_snapshots_removed,
            outbox_events_pruned: r.outbox_events_pruned,
            orphan_packs_removed: r.orphan_packs_removed,
            orphan_chunks_removed: r.orphan_chunks_removed,
            bytes_reclaimed: r.bytes_reclaimed,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SetPopoverPinnedResult {
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ActivityHeatmapDay {
    pub date: String,
    pub sessions: u64,
    pub turns: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ActivityHeatmapReport {
    pub harness: Option<String>,
    pub days: Vec<ActivityHeatmapDay>,
    pub today_sessions: u64,
    pub today_turns: u64,
    #[serde(rename = "last30dSessions")]
    pub last_30d_sessions: u64,
    #[serde(rename = "last30dTurns")]
    pub last_30d_turns: u64,
    pub total_sessions: u64,
    pub total_turns: u64,
    #[serde(rename = "activeDays30d")]
    pub active_days_30d: u64,
    pub peak_daily_turns: u64,
}

// ---------------------------------------------------------------------------
// 3.9 Embedded Tailscale Mesh Networking & Direct Peer Sync
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub auto_connect: bool,
    #[serde(default = "default_true")]
    pub auto_sync: bool,
    #[serde(default = "default_true")]
    pub allow_peer_inbound: bool,
    #[serde(default = "default_true")]
    pub tunnel_private_remotes: bool,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub control_url: String,
    #[serde(default = "default_tailscale_mesh_port")]
    pub mesh_port: u16,
}

fn default_tailscale_mesh_port() -> u16 {
    huma_storage::tailscale::DEFAULT_TAILSCALE_MESH_PORT
}

impl Default for TailscaleSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_connect: true,
            auto_sync: true,
            allow_peer_inbound: true,
            tunnel_private_remotes: true,
            hostname: String::new(),
            control_url: String::new(),
            mesh_port: default_tailscale_mesh_port(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleConnectRequest {
    pub hostname: Option<String>,
    pub control_url: Option<String>,
    pub auth_key: Option<String>,
    pub save_auth_key: Option<bool>,
    pub allow_peer_inbound: Option<bool>,
    pub tunnel_private_remotes: Option<bool>,
    pub open_browser: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleSettingsPatch {
    pub auto_connect: Option<bool>,
    pub auto_sync: Option<bool>,
    pub allow_peer_inbound: Option<bool>,
    pub tunnel_private_remotes: Option<bool>,
    pub hostname: Option<String>,
    pub control_url: Option<String>,
    pub auth_key: Option<String>,
    pub clear_auth_key: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleSelfNode {
    pub id: String,
    pub hostname: String,
    pub dns_name: String,
    pub tailscale_ips: Vec<String>,
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub user_id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TailscalePeerNode {
    pub id: String,
    pub hostname: String,
    pub dns_name: String,
    pub tailscale_ips: Vec<String>,
    pub online: bool,
    pub same_user: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cur_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<String>,
    pub connection_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
    pub is_huma_peer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub huma_device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub huma_device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub huma_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub huma_session_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub huma_head_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub huma_latest_hlc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<String>,
    #[serde(default)]
    pub syncing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleStatusReport {
    pub sidecar_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidecar_path: Option<String>,
    pub backend_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub settings: TailscaleSettings,
    pub has_saved_auth_key: bool,
    #[serde(default)]
    pub health: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_node: Option<TailscaleSelfNode>,
    #[serde(default)]
    pub peers: Vec<TailscalePeerNode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub syncing_peer_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleSyncPeersResult {
    pub synced_peers: usize,
    pub total_pulled_events: usize,
    pub total_pulled_sessions: usize,
    pub total_pulled_turns: usize,
    pub total_downloaded_bytes: u64,
    pub reports: Vec<huma_storage::tailscale::PeerSyncReport>,
    pub errors: Vec<String>,
}
