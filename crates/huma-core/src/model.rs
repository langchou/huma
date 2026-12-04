use crate::error::{CoreError, CoreResult};
use crate::hlc::{Hlc, HlcDriftWarning};
use crate::ids::{ContentHash, HarnessId, HeadId, OrgId, ProjectId, SessionId};
use crate::packfile::PackObjectLoc;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use uuid::Uuid;

/// Wire format identifier for Per-Writer WAL segments (`PHASE1_SPEC.md` §4.4).
pub const HWAL_FORMAT_V1: &str = "HWAL1";

// ---------------------------------------------------------------------------
// Project
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectKind {
    Git,
    Directory,
    Global,
}

impl ProjectKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Directory => "directory",
            Self::Global => "global",
        }
    }
}

impl fmt::Display for ProjectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProjectKind {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "git" => Ok(Self::Git),
            "directory" => Ok(Self::Directory),
            "global" => Ok(Self::Global),
            other => Err(CoreError::InvalidIdentifier {
                kind: "ProjectKind",
                value: other.to_string(),
                reason: "expected git, directory, or global".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub project_id: ProjectId,
    pub org_id: OrgId,
    pub name: String,
    pub name_hlc: Hlc,
    pub kind: ProjectKind,
    pub git_root_commit: Option<String>,
    pub git_remote_url: Option<String>,
    /// OR-Set union of harnesses observed in this project (kept sorted & deduplicated).
    pub harnesses: Vec<HarnessId>,
    pub created_at: String,
    pub updated_hlc: Hlc,
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionVisibility {
    #[default]
    Private,
    Project,
    Org,
}

impl SessionVisibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Project => "project",
            Self::Org => "org",
        }
    }
}

impl fmt::Display for SessionVisibility {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SessionVisibility {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "private" => Ok(Self::Private),
            "project" => Ok(Self::Project),
            "org" => Ok(Self::Org),
            other => Err(CoreError::InvalidIdentifier {
                kind: "SessionVisibility",
                value: other.to_string(),
                reason: "expected private, project, or org".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub session_id: SessionId,
    pub org_id: OrgId,
    pub project_id: ProjectId,
    pub display_slug: String,
    pub title: String,
    pub title_hlc: Hlc,
    pub origin_harness: HarnessId,
    pub origin_conversation_id: Option<String>,
    pub origin_device_id: String,
    pub visibility: SessionVisibility,
    pub visibility_hlc: Hlc,
    pub archived: bool,
    pub archived_hlc: Hlc,
    pub created_at: String,
    pub updated_hlc: Hlc,
}

// ---------------------------------------------------------------------------
// SessionHead & LocalHeadBinding
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeadStatus {
    #[default]
    Active,
    Archived,
    Synthesized,
}

impl HeadStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Archived => "archived",
            Self::Synthesized => "synthesized",
        }
    }
}

impl fmt::Display for HeadStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for HeadStatus {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "active" => Ok(Self::Active),
            "archived" => Ok(Self::Archived),
            "synthesized" => Ok(Self::Synthesized),
            other => Err(CoreError::InvalidIdentifier {
                kind: "HeadStatus",
                value: other.to_string(),
                reason: "expected active, archived, or synthesized".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ForkReason {
    ConcurrentContinuation,
    CrossHarnessHandoff,
    ManualFork,
    Synthesize,
    V1Migration,
}

impl ForkReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConcurrentContinuation => "concurrent-continuation",
            Self::CrossHarnessHandoff => "cross-harness-handoff",
            Self::ManualFork => "manual-fork",
            Self::Synthesize => "synthesize",
            Self::V1Migration => "v1-migration",
        }
    }
}

impl fmt::Display for ForkReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ForkReason {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "concurrent-continuation" => Ok(Self::ConcurrentContinuation),
            "cross-harness-handoff" => Ok(Self::CrossHarnessHandoff),
            "manual-fork" => Ok(Self::ManualFork),
            "synthesize" => Ok(Self::Synthesize),
            "v1-migration" => Ok(Self::V1Migration),
            other => Err(CoreError::InvalidIdentifier {
                kind: "ForkReason",
                value: other.to_string(),
                reason: "unknown fork_reason".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadForkOrigin {
    pub head_id: HeadId,
    pub turn_hash: Option<ContentHash>,
    pub snapshot_hash: Option<ContentHash>,
    pub reason: ForkReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHead {
    pub session_id: SessionId,
    pub head_id: HeadId,
    pub owner_device_id: String,
    pub owner_actor_id: Option<String>,
    pub harness: HarnessId,
    pub source_conversation_id: Option<String>,
    pub head_snapshot_hash: Option<ContentHash>,
    pub tip_turn_hash: Option<ContentHash>,
    pub forked_from: Option<HeadForkOrigin>,
    pub status: HeadStatus,
    pub turn_count: u64,
    pub artifact_count: u64,
    pub has_native_mirror: bool,
    pub native_mirror_hydrated: bool,
    pub native_mirror_redacted: bool,
    pub last_turn_at: Option<String>,
    pub updated_hlc: Hlc,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalHeadBinding {
    pub harness: HarnessId,
    pub source_conversation_id: String,
    pub session_id: SessionId,
    pub head_id: HeadId,
    pub bound_project_id: ProjectId,
    pub last_ingested_mtime_ms: Option<i64>,
    pub last_ingested_turn_cnt: u64,
    pub bound_at: String,
}

// ---------------------------------------------------------------------------
// TurnObject & Supporting Value Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnRole {
    User,
    Assistant,
    System,
    Tool,
}

impl TurnRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::System => "system",
            Self::Tool => "tool",
        }
    }
}

impl fmt::Display for TurnRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TurnRole {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "user" => Ok(Self::User),
            "assistant" => Ok(Self::Assistant),
            "system" => Ok(Self::System),
            "tool" => Ok(Self::Tool),
            other => Err(CoreError::InvalidIdentifier {
                kind: "TurnRole",
                value: other.to_string(),
                reason: "expected user, assistant, system, or tool".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnType {
    #[default]
    Message,
    ToolCall,
    ToolResult,
    Checkpoint,
    Synthesize,
    SystemEvent,
}

impl TurnType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::ToolCall => "tool_call",
            Self::ToolResult => "tool_result",
            Self::Checkpoint => "checkpoint",
            Self::Synthesize => "synthesize",
            Self::SystemEvent => "system_event",
        }
    }
}

impl fmt::Display for TurnType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TurnType {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "message" => Ok(Self::Message),
            "tool_call" => Ok(Self::ToolCall),
            "tool_result" => Ok(Self::ToolResult),
            "checkpoint" => Ok(Self::Checkpoint),
            "synthesize" => Ok(Self::Synthesize),
            "system_event" => Ok(Self::SystemEvent),
            other => Err(CoreError::InvalidIdentifier {
                kind: "TurnType",
                value: other.to_string(),
                reason: "unknown turn_type".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnStatus {
    #[default]
    Completed,
    Error,
    Cancelled,
    InProgress,
}

impl TurnStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Error => "error",
            Self::Cancelled => "cancelled",
            Self::InProgress => "in_progress",
        }
    }
}

impl fmt::Display for TurnStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TurnStatus {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "completed" => Ok(Self::Completed),
            "error" => Ok(Self::Error),
            "cancelled" => Ok(Self::Cancelled),
            "in_progress" => Ok(Self::InProgress),
            other => Err(CoreError::InvalidIdentifier {
                kind: "TurnStatus",
                value: other.to_string(),
                reason: "expected completed, error, cancelled, or in_progress".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arguments: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeProvenance {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnObject {
    pub turn_hash: ContentHash,
    pub session_id: SessionId,
    pub parent_turn_ids: Vec<ContentHash>,
    pub seq_hint: u64,
    pub step_index: Option<u64>,
    pub role: TurnRole,
    pub turn_type: TurnType,
    pub source_harness: HarnessId,
    pub source_device: String,
    pub model: Option<String>,
    pub status: TurnStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_provenance: Option<CodeProvenance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pack_hash: Option<ContentHash>,
    #[serde(default)]
    pub dlp_redactions: u32,
    pub created_at: String,
    pub hlc: Hlc,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

impl TurnObject {
    /// Returns a UTF-8 safe preview of up to 512 characters for list views and SQLite summaries.
    pub fn content_preview(&self) -> String {
        self.content.chars().take(512).collect()
    }
}

// ---------------------------------------------------------------------------
// SnapshotObject & ArtifactEntry
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotKind {
    Auto,
    Checkpoint,
    Fork,
    HeadLatest,
    Synthesize,
}

impl SnapshotKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Checkpoint => "checkpoint",
            Self::Fork => "fork",
            Self::HeadLatest => "head_latest",
            Self::Synthesize => "synthesize",
        }
    }

    /// Per ADR-5, only `head_latest`, `checkpoint`, `fork`, and `synthesize` snapshots package
    /// large native binary mirrors (`.db`/`.pb`); high-frequency `auto` snapshots skip them.
    pub const fn captures_native_mirror(self) -> bool {
        !matches!(self, Self::Auto)
    }
}

impl fmt::Display for SnapshotKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SnapshotKind {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "auto" => Ok(Self::Auto),
            "checkpoint" => Ok(Self::Checkpoint),
            "fork" => Ok(Self::Fork),
            "head_latest" => Ok(Self::HeadLatest),
            "synthesize" => Ok(Self::Synthesize),
            other => Err(CoreError::InvalidIdentifier {
                kind: "SnapshotKind",
                value: other.to_string(),
                reason: "unknown snapshot_kind".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    User,
    NativeMirror,
    Context,
}

impl ArtifactKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::NativeMirror => "native_mirror",
            Self::Context => "context",
        }
    }
}

impl fmt::Display for ArtifactKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ArtifactKind {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "user" => Ok(Self::User),
            "native_mirror" => Ok(Self::NativeMirror),
            "context" => Ok(Self::Context),
            other => Err(CoreError::InvalidIdentifier {
                kind: "ArtifactKind",
                value: other.to_string(),
                reason: "expected user, native_mirror, or context".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DlpStatus {
    #[default]
    Clean,
    Redacted,
    StrippedByPolicy,
    Warned,
}

impl DlpStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Redacted => "redacted",
            Self::StrippedByPolicy => "stripped_by_policy",
            Self::Warned => "warned",
        }
    }
}

impl fmt::Display for DlpStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DlpStatus {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "clean" => Ok(Self::Clean),
            "redacted" => Ok(Self::Redacted),
            "stripped_by_policy" => Ok(Self::StrippedByPolicy),
            "warned" => Ok(Self::Warned),
            other => Err(CoreError::InvalidIdentifier {
                kind: "DlpStatus",
                value: other.to_string(),
                reason: "unknown dlp_status".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactEntry {
    pub relative_path: String,
    pub artifact_kind: ArtifactKind,
    pub content_sha256: ContentHash,
    pub size_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    pub chunk_hashes: Vec<ContentHash>,
    #[serde(default)]
    pub dlp_status: DlpStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotObject {
    pub snapshot_hash: ContentHash,
    pub session_id: SessionId,
    pub head_id: HeadId,
    pub parent_snapshot_hash: Option<ContentHash>,
    pub tip_turn_hash: Option<ContentHash>,
    pub snapshot_kind: SnapshotKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_blob_sha256: Option<ContentHash>,
    #[serde(default)]
    pub artifacts: Vec<ArtifactEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pack_hash: Option<ContentHash>,
    pub created_at: String,
    pub hlc: Hlc,
}

// ---------------------------------------------------------------------------
// DLP Audit Events
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DlpTargetKind {
    Turn,
    UserArtifact,
    NativeMirror,
}

impl DlpTargetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Turn => "turn",
            Self::UserArtifact => "user_artifact",
            Self::NativeMirror => "native_mirror",
        }
    }
}

impl fmt::Display for DlpTargetKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DlpTargetKind {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "turn" => Ok(Self::Turn),
            "user_artifact" => Ok(Self::UserArtifact),
            "native_mirror" => Ok(Self::NativeMirror),
            other => Err(CoreError::InvalidIdentifier {
                kind: "DlpTargetKind",
                value: other.to_string(),
                reason: "expected turn, user_artifact, or native_mirror".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DlpActionTaken {
    Redacted,
    Stripped,
    Blocked,
    Warned,
}

impl DlpActionTaken {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Redacted => "redacted",
            Self::Stripped => "stripped",
            Self::Blocked => "blocked",
            Self::Warned => "warned",
        }
    }
}

impl fmt::Display for DlpActionTaken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DlpActionTaken {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "redacted" => Ok(Self::Redacted),
            "stripped" => Ok(Self::Stripped),
            "blocked" => Ok(Self::Blocked),
            "warned" => Ok(Self::Warned),
            other => Err(CoreError::InvalidIdentifier {
                kind: "DlpActionTaken",
                value: other.to_string(),
                reason: "expected redacted, stripped, blocked, or warned".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlpAuditEvent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub session_id: SessionId,
    pub head_id: HeadId,
    pub target_kind: DlpTargetKind,
    pub target_ref: String,
    pub rule_id: String,
    pub action_taken: DlpActionTaken,
    pub match_count: u32,
    pub created_at: String,
}

// ---------------------------------------------------------------------------
// Vault Keys & HUMAENC2 Encryption Tiers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncTier {
    E2eePassphrase,
    E2eeX25519,
    EnterpriseKms,
}

impl EncTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::E2eePassphrase => "e2ee_passphrase",
            Self::E2eeX25519 => "e2ee_x25519",
            Self::EnterpriseKms => "enterprise_kms",
        }
    }

    /// Wire `TierId` byte in the `HUMAENC2` header (`PHASE1_SPEC.md` §4.3).
    pub const fn wire_tier_id(self) -> u8 {
        match self {
            Self::E2eePassphrase => 0x01,
            Self::E2eeX25519 => 0x02,
            Self::EnterpriseKms => 0x03,
        }
    }

    pub fn from_wire_tier_id(id: u8) -> CoreResult<Self> {
        match id {
            0x01 => Ok(Self::E2eePassphrase),
            0x02 => Ok(Self::E2eeX25519),
            0x03 => Ok(Self::EnterpriseKms),
            other => Err(CoreError::Crypto(format!("unknown HUMAENC2 TierId: 0x{other:02x}"))),
        }
    }
}

impl fmt::Display for EncTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for EncTier {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "e2ee_passphrase" => Ok(Self::E2eePassphrase),
            "e2ee_x25519" => Ok(Self::E2eeX25519),
            "enterprise_kms" => Ok(Self::EnterpriseKms),
            other => Err(CoreError::InvalidIdentifier {
                kind: "EncTier",
                value: other.to_string(),
                reason: "expected e2ee_passphrase, e2ee_x25519, or enterprise_kms".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "scopeType", content = "scopeId", rename_all = "snake_case")]
pub enum KeyScope {
    Vault(String),
    Project(ProjectId),
    Session(SessionId),
}

impl KeyScope {
    pub const fn scope_type(&self) -> &'static str {
        match self {
            Self::Vault(_) => "vault",
            Self::Project(_) => "project",
            Self::Session(_) => "session",
        }
    }

    pub fn scope_id(&self) -> String {
        match self {
            Self::Vault(id) => id.clone(),
            Self::Project(id) => id.to_string(),
            Self::Session(id) => id.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultKeyStatus {
    #[default]
    Active,
    Rotated,
    Revoked,
}

impl VaultKeyStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Rotated => "rotated",
            Self::Revoked => "revoked",
        }
    }
}

impl fmt::Display for VaultKeyStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for VaultKeyStatus {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "active" => Ok(Self::Active),
            "rotated" => Ok(Self::Rotated),
            "revoked" => Ok(Self::Revoked),
            other => Err(CoreError::InvalidIdentifier {
                kind: "VaultKeyStatus",
                value: other.to_string(),
                reason: "expected active, rotated, or revoked".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultKeyMeta {
    pub key_id: String,
    pub scope: KeyScope,
    pub enc_tier: EncTier,
    pub wrapped_dek_b64: String,
    pub kek_ref: String,
    pub status: VaultKeyStatus,
    pub created_at: String,
}

// ---------------------------------------------------------------------------
// In-Process Desktop Events (HumaEvent)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HumaEvent {
    #[serde(rename_all = "camelCase")]
    HeadUpdated {
        session_id: SessionId,
        head_id: HeadId,
        turns_added: usize,
    },
    #[serde(rename_all = "camelCase")]
    HeadForked {
        session_id: SessionId,
        head_id: HeadId,
        forked_from_head_id: HeadId,
        reason: ForkReason,
    },
    #[serde(rename_all = "camelCase")]
    SessionCreated {
        project_id: ProjectId,
        session_id: SessionId,
        origin_harness: HarnessId,
    },
    #[serde(rename_all = "camelCase")]
    DlpTriggered {
        session_id: SessionId,
        head_id: HeadId,
        target_kind: DlpTargetKind,
        action: DlpActionTaken,
        match_count: u32,
    },
    #[serde(rename_all = "camelCase")]
    ClockSkewDetected { warning: HlcDriftWarning },
}

// ---------------------------------------------------------------------------
// Per-Writer WAL Format (HWAL1, PHASE1_SPEC.md §4.4)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagOp {
    Add,
    Remove,
}

/// One of the 4 idempotent remote domain events recorded in `HWAL1` segments.
///
/// Note: Local-only `pack_ready` outbox entries never appear in remote `HWAL1` segments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HwalEventPayload {
    #[serde(rename_all = "camelCase")]
    ProjectUpsert {
        project_id: ProjectId,
        org_id: OrgId,
        name: String,
        /// Serialized as `projectKind` so it never collides with the outer `"kind": "project_upsert"` tag.
        project_kind: ProjectKind,
        git_root_commit: Option<String>,
        git_remote_url: Option<String>,
        harnesses: Vec<HarnessId>,
        created_at: String,
    },
    #[serde(rename_all = "camelCase")]
    SessionUpsert {
        project_id: ProjectId,
        session_id: SessionId,
        display_slug: String,
        title: String,
        origin_harness: HarnessId,
        origin_conversation_id: Option<String>,
        origin_device_id: String,
        visibility: SessionVisibility,
        archived: bool,
        created_at: String,
    },
    #[serde(rename_all = "camelCase")]
    HeadAdvance {
        project_id: ProjectId,
        session_id: SessionId,
        head_id: HeadId,
        harness: HarnessId,
        source_conversation_id: Option<String>,
        snapshot_hash: ContentHash,
        tip_turn_hash: Option<ContentHash>,
        pack_hash: ContentHash,
        required_chunks: Vec<ContentHash>,
        /// Lightweight disaggregated text-blob chunks required for instant FTS5 rehydration
        /// (separate from heavy `native_mirror` chunks fetched lazily on demand).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        turn_blob_chunks: Vec<ContentHash>,
        forked_from: Option<HeadForkOrigin>,
    },
    #[serde(rename_all = "camelCase")]
    TagDelta {
        session_id: SessionId,
        tag: String,
        op: TagOp,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HwalEvent {
    pub event_id: Uuid,
    pub hlc: Hlc,
    #[serde(flatten)]
    pub payload: HwalEventPayload,
}

impl HwalEvent {
    pub const fn event_type(&self) -> &'static str {
        match &self.payload {
            HwalEventPayload::ProjectUpsert { .. } => "project_upsert",
            HwalEventPayload::SessionUpsert { .. } => "session_upsert",
            HwalEventPayload::HeadAdvance { .. } => "head_advance",
            HwalEventPayload::TagDelta { .. } => "tag_delta",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HwalSegment {
    pub format: String,
    pub writer_device_id: String,
    pub hlc_min: Hlc,
    pub hlc_max: Hlc,
    pub events: Vec<HwalEvent>,
    /// Optional Plan C (`HPAK1`) packfile location records for objects uploaded alongside this WAL.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub object_locations: Vec<PackObjectLoc>,
}

impl HwalSegment {
    pub fn new(writer_device_id: impl Into<String>, events: Vec<HwalEvent>) -> CoreResult<Self> {
        let mut hlc_min: Option<Hlc> = None;
        let mut hlc_max: Option<Hlc> = None;
        for ev in &events {
            hlc_min = Some(match hlc_min {
                Some(cur) => cur.min(ev.hlc),
                None => ev.hlc,
            });
            hlc_max = Some(match hlc_max {
                Some(cur) => cur.max(ev.hlc),
                None => ev.hlc,
            });
        }
        let (Some(hlc_min), Some(hlc_max)) = (hlc_min, hlc_max) else {
            return Err(CoreError::Other(
                "cannot construct HWAL1 segment with zero events".to_string(),
            ));
        };
        Ok(Self {
            format: HWAL_FORMAT_V1.to_string(),
            writer_device_id: writer_device_id.into(),
            hlc_min,
            hlc_max,
            events,
            object_locations: Vec::new(),
        })
    }

    /// Attaches Plan C (`HPAK1`) object location records to this `HWAL1` segment.
    pub fn with_object_locations(mut self, locations: Vec<PackObjectLoc>) -> Self {
        self.object_locations = locations;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::sha256_bytes;

    #[test]
    fn hwal_segment_round_trips_all_four_event_kinds() {
        let node = Hlc::node_id_from_device("mac-studio-4a1b");
        let h1 = Hlc::new(1_733_162_400_000, 0, node).unwrap();
        let h2 = Hlc::new(1_733_162_400_001, 0, node).unwrap();
        let h3 = Hlc::new(1_733_162_400_002, 0, node).unwrap();
        let h4 = Hlc::new(1_733_162_400_003, 0, node).unwrap();
        let project_id = ProjectId::new("git-8f91a2c3d4e5f607").unwrap();
        let session_id =
            SessionId::deterministic_v7(1_733_162_400_000, &project_id, HarnessId::Antigravity, "conv-1");
        let head_id = HeadId::new("mac-studio-4a1b", HarnessId::Antigravity, "main");
        let snap_hash = ContentHash::from_bytes(sha256_bytes(b"snap"));
        let turn_hash = ContentHash::from_bytes(sha256_bytes(b"turn"));
        let pack_hash = ContentHash::from_bytes(sha256_bytes(b"pack"));
        let chunk_hash = ContentHash::from_bytes(sha256_bytes(b"chunk"));

        let seg = HwalSegment::new(
            "mac-studio-4a1b",
            vec![
                HwalEvent {
                    event_id: Uuid::now_v7(),
                    hlc: h1,
                    payload: HwalEventPayload::ProjectUpsert {
                        project_id: project_id.clone(),
                        org_id: OrgId::local(),
                        name: "huma".to_string(),
                        project_kind: ProjectKind::Git,
                        git_root_commit: Some("1111111111111111111111111111111111111111".to_string()),
                        git_remote_url: Some("github.com/langchou/huma".to_string()),
                        harnesses: vec![HarnessId::Antigravity],
                        created_at: "2026-12-03T09:00:00Z".to_string(),
                    },
                },
                HwalEvent {
                    event_id: Uuid::now_v7(),
                    hlc: h2,
                    payload: HwalEventPayload::SessionUpsert {
                        project_id: project_id.clone(),
                        session_id,
                        display_slug: "refactor-v2".to_string(),
                        title: "Refactor v2".to_string(),
                        origin_harness: HarnessId::Antigravity,
                        origin_conversation_id: Some("conv-1".to_string()),
                        origin_device_id: "mac-studio-4a1b".to_string(),
                        visibility: SessionVisibility::Private,
                        archived: false,
                        created_at: "2026-12-03T09:00:01Z".to_string(),
                    },
                },
                HwalEvent {
                    event_id: Uuid::now_v7(),
                    hlc: h3,
                    payload: HwalEventPayload::HeadAdvance {
                        project_id,
                        session_id,
                        head_id,
                        harness: HarnessId::Antigravity,
                        source_conversation_id: Some("conv-1".to_string()),
                        snapshot_hash: snap_hash,
                        tip_turn_hash: Some(turn_hash),
                        pack_hash,
                        required_chunks: vec![chunk_hash],
                        turn_blob_chunks: vec![],
                        forked_from: None,
                    },
                },
                HwalEvent {
                    event_id: Uuid::now_v7(),
                    hlc: h4,
                    payload: HwalEventPayload::TagDelta {
                        session_id,
                        tag: "v2".to_string(),
                        op: TagOp::Add,
                    },
                },
            ],
        )
        .unwrap();

        assert_eq!(seg.format, HWAL_FORMAT_V1);
        assert_eq!(seg.hlc_min, h1);
        assert_eq!(seg.hlc_max, h4);

        let json = serde_json::to_string(&seg).unwrap();
        let parsed: HwalSegment = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, seg);
    }

    #[test]
    fn enc_tier_wire_ids_match_humaenc2_spec() {
        assert_eq!(EncTier::E2eePassphrase.wire_tier_id(), 0x01);
        assert_eq!(EncTier::E2eeX25519.wire_tier_id(), 0x02);
        assert_eq!(EncTier::EnterpriseKms.wire_tier_id(), 0x03);
        assert_eq!(EncTier::from_wire_tier_id(0x01).unwrap(), EncTier::E2eePassphrase);
        assert_eq!(EncTier::from_wire_tier_id(0x02).unwrap(), EncTier::E2eeX25519);
        assert_eq!(EncTier::from_wire_tier_id(0x03).unwrap(), EncTier::EnterpriseKms);
        assert!(EncTier::from_wire_tier_id(0x99).is_err());
    }
}
