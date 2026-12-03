use crate::error::AdapterResult;
use huma_core::ids::{ContentHash, HarnessId};
use huma_core::model::{
    ArtifactKind, CodeProvenance, DlpStatus, Session, SessionHead, SnapshotObject, TokenUsage,
    ToolCall, TurnObject, TurnRole, TurnStatus, TurnType,
};
use huma_core::tcc::{default_home_dir_lexical, is_macos_tcc_protected_path_for};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Execution environment passed to adapters so tests and Desktop can override home directory,
/// platform flags, application directories, and harness-specific env vars (`CLAUDE_CONFIG_DIR`,
/// `CODEX_HOME`, `HUMA_HARNESS_HOME`, etc.) cleanly without mutating global process state.
///
/// When `is_isolated_home == true` (default for [`AdapterEnv::with_home`]), adapters MUST NOT
/// read ambient host environment variables, `/Applications`, or host PATH directories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterEnv {
    pub home_dir: PathBuf,
    pub is_macos: bool,
    pub is_windows: bool,
    pub is_isolated_home: bool,
    pub applications_dirs: Vec<PathBuf>,
    pub env_overrides: BTreeMap<String, String>,
}

impl AdapterEnv {
    /// Captures the ambient environment, honoring `HUMA_HARNESS_HOME` when set.
    pub fn current() -> Self {
        let harness_home_override = std::env::var("HUMA_HARNESS_HOME")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let is_isolated_home = harness_home_override.is_some();

        let home = harness_home_override
            .or_else(default_home_dir_lexical)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));

        let applications_dirs = if is_isolated_home {
            Vec::new()
        } else if cfg!(target_os = "macos") {
            vec![PathBuf::from("/Applications"), home.join("Applications")]
        } else {
            Vec::new()
        };

        Self {
            home_dir: home,
            is_macos: cfg!(target_os = "macos"),
            is_windows: cfg!(target_os = "windows"),
            is_isolated_home,
            applications_dirs,
            env_overrides: BTreeMap::new(),
        }
    }

    /// Creates a hermetic test environment rooted at `home_dir` (`is_isolated_home = true`).
    pub fn with_home(home_dir: impl Into<PathBuf>) -> Self {
        Self {
            home_dir: home_dir.into(),
            is_macos: cfg!(target_os = "macos"),
            is_windows: cfg!(target_os = "windows"),
            is_isolated_home: true,
            applications_dirs: Vec::new(),
            env_overrides: BTreeMap::new(),
        }
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env_overrides.insert(key.into(), value.into());
        self
    }

    pub fn with_macos(mut self, is_macos: bool) -> Self {
        self.is_macos = is_macos;
        if is_macos {
            self.is_windows = false;
        }
        self
    }

    pub fn with_windows(mut self, is_windows: bool) -> Self {
        self.is_windows = is_windows;
        if is_windows {
            self.is_macos = false;
        }
        self
    }

    pub fn with_applications_dirs(mut self, dirs: Vec<PathBuf>) -> Self {
        self.applications_dirs = dirs;
        self
    }

    /// Resolves an environment variable, checking `env_overrides` first.
    /// When `is_isolated_home == true`, NEVER falls back to ambient process env vars.
    pub fn env_var(&self, key: &str) -> Option<String> {
        if let Some(v) = self.env_overrides.get(key) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
            return None;
        }
        if self.is_isolated_home {
            return None;
        }
        std::env::var(key)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// Pure-lexical zero-syscall macOS TCC check scoped to this environment's `home_dir`.
    pub fn is_tcc_protected(&self, path: impl AsRef<Path>) -> bool {
        let home = self.home_dir.to_string_lossy();
        let target = path.as_ref().to_string_lossy();
        is_macos_tcc_protected_path_for(&target, Some(&home), self.is_macos)
    }
}

impl Default for AdapterEnv {
    fn default() -> Self {
        Self::current()
    }
}

// ---------------------------------------------------------------------------
// Discovery & Listing DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessDetection {
    pub harness: HarnessId,
    pub display_name: String,
    pub detected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListFilter {
    /// Optional isolated environment override (defaults to [`AdapterEnv::current()`] if `None`).
    pub env: Option<AdapterEnv>,
    pub project_path: Option<String>,
    pub include_subagents: bool,
    pub limit: Option<usize>,
    /// Conservative mtime watermark in Unix milliseconds for fast-skipping unchanged sessions.
    pub modified_after_ms: Option<i64>,
}

impl ListFilter {
    pub fn effective_env(&self) -> AdapterEnv {
        self.env.clone().unwrap_or_else(AdapterEnv::current)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveSessionSummary {
    pub harness: HarnessId,
    pub conversation_id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    #[serde(default)]
    pub workspace_paths: Vec<String>,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_mtime_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness_project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_conversation_id: Option<String>,
    pub has_transcript: bool,
    /// True when a native `.db`/`.pb` conversation store exists on disk even without a JSONL transcript.
    #[serde(default)]
    pub has_native_store: bool,
}

// ---------------------------------------------------------------------------
// Export DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOptions {
    /// Optional isolated environment override (defaults to [`AdapterEnv::current()`] if `None`).
    pub env: Option<AdapterEnv>,
    pub include_tool_results: bool,
    pub include_system_messages: bool,
    /// When `false`, skips reading large native binary mirrors (`.db`/`.pb`) for lightweight `Auto` captures.
    pub include_native_mirror: bool,
    /// When `true`, keeps oversized `transcript_full.jsonl` artifacts (>512 KiB).
    pub include_full_transcript: bool,
    /// Optional incremental cursor: only emit turns strictly newer than `since_step_index`.
    pub since_step_index: Option<u64>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            env: None,
            include_tool_results: true,
            include_system_messages: true,
            include_native_mirror: true,
            include_full_transcript: false,
            since_step_index: None,
        }
    }
}

impl ExportOptions {
    pub fn effective_env(&self) -> AdapterEnv {
        self.env.clone().unwrap_or_else(AdapterEnv::current)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedTurn {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_index: Option<u64>,
    pub role: TurnRole,
    #[serde(default)]
    pub turn_type: TurnType,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub status: TurnStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_provenance: Option<CodeProvenance>,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_parent_turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedArtifact {
    pub relative_path: String,
    pub artifact_kind: ArtifactKind,
    pub bytes: Vec<u8>,
    pub mime_type: Option<String>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedSession {
    pub harness: HarnessId,
    pub conversation_id: String,
    pub title: String,
    pub project_path: Option<String>,
    pub workspace_paths: Vec<String>,
    pub code_commit_sha: Option<String>,
    pub code_branch: Option<String>,
    pub tags: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    pub turns: Vec<ExportedTurn>,
    pub artifacts: Vec<ExportedArtifact>,
    pub context_markdown: Option<String>,
    pub metadata: Option<serde_json::Value>,
}

// ---------------------------------------------------------------------------
// Hydrated Restore DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HydratedArtifact {
    pub relative_path: String,
    pub artifact_kind: ArtifactKind,
    pub content_sha256: ContentHash,
    pub bytes: Vec<u8>,
    pub mime_type: Option<String>,
    pub dlp_status: DlpStatus,
}

/// Optional additional branch head supplied when restoring multi-head DAGs into tree-native
/// harnesses such as `pi` (`PHASE1_SPEC.md` §7.2 #8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HydratedBranchHead {
    pub head: SessionHead,
    pub turns: Vec<TurnObject>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HydratedHeadSnapshot {
    pub session: Session,
    pub head: SessionHead,
    pub snapshot: SnapshotObject,
    pub turns: Vec<TurnObject>,
    pub artifacts: Vec<HydratedArtifact>,
    pub context_markdown: Option<String>,
    /// Optional sibling heads for tree-native harnesses (`pi`). Empty for single-head restores.
    pub extra_heads: Vec<HydratedBranchHead>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RestoreMode {
    #[default]
    Auto,
    Native,
    ConversationService,
    Handoff,
    AgyCli,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreOptions {
    /// Optional isolated environment override (defaults to [`AdapterEnv::current()`] if `None`).
    pub env: Option<AdapterEnv>,
    pub target_project_path: Option<PathBuf>,
    /// Explicit destination conversation ID for collision-free multi-head coexistence (`PHASE1_SPEC.md` §6).
    /// When `Some`, adapters MUST write under this ID instead of overwriting `head.source_conversation_id`.
    pub target_conversation_id: Option<String>,
    pub mode: RestoreMode,
    pub model: Option<String>,
    pub out_dir: Option<PathBuf>,
    pub dry_run: bool,
    pub force: bool,
}

impl RestoreOptions {
    pub fn effective_env(&self) -> AdapterEnv {
        self.env.clone().unwrap_or_else(AdapterEnv::current)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreResult {
    pub harness: HarnessId,
    pub mode: RestoreMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launch_command: Option<String>,
    pub instructions: String,
    #[serde(default)]
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// HarnessAdapter Trait (PHASE1_SPEC.md §5.2)
// ---------------------------------------------------------------------------

#[async_trait::async_trait]
pub trait HarnessAdapter: Send + Sync {
    fn id(&self) -> HarnessId;
    fn display_name(&self) -> &'static str;

    /// Zero-TCC-popup harness detection (must pass `env.is_tcc_protected` first).
    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection>;

    /// Lightweight enumeration of live local sessions (metadata & mtime only, no heavy body parsing).
    async fn list_sessions(&self, filter: &ListFilter) -> AdapterResult<Vec<LiveSessionSummary>>;

    /// Exports a full or incremental session (opening third-party SQLite DBs read-only with WAL handling).
    async fn export_session(
        &self,
        conversation_id: &str,
        opts: &ExportOptions,
    ) -> AdapterResult<ExportedSession>;

    /// Restores any `SessionHead` snapshot into the local harness.
    /// If `opts.target_conversation_id` specifies a derived fork ID, MUST NOT overwrite the parent head.
    async fn restore_head(
        &self,
        snapshot: &HydratedHeadSnapshot,
        opts: &RestoreOptions,
    ) -> AdapterResult<RestoreResult>;
}
