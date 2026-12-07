//! Zero-friction conversion bridge between `huma-adapters` DTOs and `huma-core` ingest/hydrate
//! pipelines (`PHASE1_SPEC.md` §5.2 & §6).
//!
//! Bridges:
//! - [`ExportedSession`] / [`ExportedTurn`] / [`ExportedArtifact`] -> `huma_core::ingest::{IngestRequest, IngestTurn, IngestArtifact}`
//!   - Preserves `native_turn_id` & `native_parent_turn_id` cleanly in `TurnObject.metadata`
//!   - Preserves session-level `workspace_paths`, `code_commit_sha`, `code_branch`, `metadata`,
//!     and artifact summaries cleanly in turn/session metadata without polluting user artifacts
//!   - Supports explicit `source_mtime_ms` (falling back to `ExportedSession.updated_at`) and
//!     TCC-aligned `ResolveProjectOptions` derived from [`AdapterEnv`]
//! - `huma_core::ingest::HydratedHeadData` -> [`HydratedHeadSnapshot`] (including `TryFrom` and
//!   optional `additional_heads` for Pi native multi-head tree restore!)

use crate::error::{AdapterError, AdapterResult};
use crate::generic::utils::parse_timestamp_ms;
use crate::types::{
    AdapterEnv, ExportedArtifact, ExportedSession, ExportedTurn, HydratedArtifact,
    HydratedBranchHead, HydratedHeadSnapshot,
};
use huma_core::fingerprint::{ProjectIdentity, ResolveProjectOptions};
use huma_core::ids::OrgId;
use huma_core::ingest::{
    HydratedArtifactData, HydratedHeadData, IngestArtifact, IngestRequest, IngestTurn,
};
use huma_core::model::{ArtifactKind, DlpStatus, SessionVisibility, SnapshotKind, TurnObject};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};

/// Turn metadata JSON key preserving [`ExportedTurn::native_turn_id`].
pub const META_NATIVE_TURN_ID_KEY: &str = "nativeTurnId";
/// Turn metadata JSON key preserving [`ExportedTurn::native_parent_turn_id`].
pub const META_NATIVE_PARENT_TURN_ID_KEY: &str = "nativeParentTurnId";
/// Turn metadata JSON key embedding [`ExportedSessionMetadata`] when a session has `>= 1` turns.
pub const META_SESSION_METADATA_KEY: &str = "humaSession";
/// Fallback internal context artifact path used to preserve [`ExportedSessionMetadata`] on
/// zero-turn sessions (e.g. native `.db`-only sessions without a parsed transcript).
pub const BRIDGE_SESSION_METADATA_ARTIFACT_PATH: &str = ".huma-native/huma/session-metadata.json";

/// Session-level adapter metadata preserved across `ExportedSession` -> `IngestRequest` ->
/// `HydratedHeadData` -> `HydratedHeadSnapshot` round-trips.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedSessionMetadata {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub artifact_summaries: BTreeMap<String, String>,
}

impl ExportedSessionMetadata {
    pub fn from_exported(exported: &ExportedSession) -> Self {
        let mut artifact_summaries = BTreeMap::new();
        for art in &exported.artifacts {
            if let Some(summary) = art
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                artifact_summaries.insert(art.relative_path.clone(), summary.to_string());
            }
        }
        Self {
            workspace_paths: exported.workspace_paths.clone(),
            code_commit_sha: exported
                .code_commit_sha
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            code_branch: exported
                .code_branch
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            metadata: exported.metadata.clone(),
            artifact_summaries,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.workspace_paths.is_empty()
            && self.code_commit_sha.is_none()
            && self.code_branch.is_none()
            && self.metadata.is_none()
            && self.artifact_summaries.is_empty()
    }
}

/// Options governing [`exported_session_to_ingest_request`].
#[derive(Debug, Clone)]
pub struct IngestBridgeOptions {
    pub org_id: OrgId,
    pub device_id: String,
    pub owner_actor_id: Option<String>,
    pub project_identity_override: Option<ProjectIdentity>,
    pub resolve_project_options: ResolveProjectOptions,
    pub visibility: SessionVisibility,
    /// Optional explicit mtime watermark (Unix ms, e.g. from `LiveSessionSummary.updated_mtime_ms`).
    /// When `None`, falls back to parsing `ExportedSession.updated_at`.
    pub source_mtime_ms: Option<i64>,
    pub snapshot_kind: SnapshotKind,
    pub checkpoint_name: Option<String>,
    /// Additional tags merged and deduplicated with `ExportedSession.tags`.
    pub extra_tags: Vec<String>,
}

impl Default for IngestBridgeOptions {
    fn default() -> Self {
        Self {
            org_id: OrgId::local(),
            device_id: "local-device".to_string(),
            owner_actor_id: None,
            project_identity_override: None,
            resolve_project_options: ResolveProjectOptions::default(),
            visibility: SessionVisibility::Private,
            source_mtime_ms: None,
            snapshot_kind: SnapshotKind::HeadLatest,
            checkpoint_name: None,
            extra_tags: Vec::new(),
        }
    }
}

impl IngestBridgeOptions {
    pub fn for_device(device_id: impl Into<String>) -> Self {
        Self {
            device_id: device_id.into(),
            ..Default::default()
        }
    }

    pub fn with_org_id(mut self, org_id: OrgId) -> Self {
        self.org_id = org_id;
        self
    }

    pub fn with_owner_actor_id(mut self, actor_id: impl Into<String>) -> Self {
        self.owner_actor_id = Some(actor_id.into());
        self
    }

    pub fn with_project_identity(mut self, identity: ProjectIdentity) -> Self {
        self.project_identity_override = Some(identity);
        self
    }

    /// Aligns core project-identity resolution (`home_dir`, `is_macos`) with an [`AdapterEnv`]
    /// so TCC protection boundaries stay identical across adapter & core layers.
    pub fn with_adapter_env(mut self, env: &AdapterEnv) -> Self {
        self.resolve_project_options = ResolveProjectOptions {
            home_dir: Some(env.home_dir.to_string_lossy().into_owned()),
            is_macos: env.is_macos,
        };
        self
    }

    pub fn with_visibility(mut self, visibility: SessionVisibility) -> Self {
        self.visibility = visibility;
        self
    }

    pub fn with_source_mtime_ms(mut self, mtime_ms: i64) -> Self {
        self.source_mtime_ms = Some(mtime_ms);
        self
    }

    pub fn with_snapshot_kind(mut self, snapshot_kind: SnapshotKind) -> Self {
        self.snapshot_kind = snapshot_kind;
        self
    }

    pub fn with_checkpoint_name(mut self, name: impl Into<String>) -> Self {
        self.checkpoint_name = Some(name.into());
        self
    }

    pub fn with_extra_tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.extra_tags.extend(tags.into_iter().map(Into::into));
        self
    }
}

/// Options governing [`hydrated_head_data_to_snapshot_with_options`].
#[derive(Debug, Clone, Default)]
pub struct HydrateBridgeOptions {
    /// Optional sibling heads of the same session for tree-native multi-head restores (e.g. `pi`).
    pub additional_heads: Vec<HydratedHeadData>,
    /// When `false` (default), omits unhydrated or DLP-stripped placeholder artifacts
    /// (`!art.hydrated`) so adapters do not materialize empty files or mis-trigger native restore
    /// in `RestoreMode::Auto`.
    pub include_unhydrated_artifacts: bool,
    /// When `true`, clears `TurnObject::usage` across both primary and sibling branch turns so
    /// mirrored/restored session files written into local agent directories are not double-counted
    /// by external token/cost analyzers (e.g. Magpie, ccusage). Huma's own vault DB/CAS keeps
    /// original usage intact.
    pub strip_usage: bool,
}

impl HydrateBridgeOptions {
    pub fn with_additional_heads(mut self, heads: Vec<HydratedHeadData>) -> Self {
        self.additional_heads = heads;
        self
    }

    pub fn with_include_unhydrated_artifacts(mut self, include: bool) -> Self {
        self.include_unhydrated_artifacts = include;
        self
    }

    pub fn with_strip_usage(mut self, strip: bool) -> Self {
        self.strip_usage = strip;
        self
    }
}

/// Clears `usage` metadata on every turn (primary head and all sibling branch heads) inside a
/// [`HydratedHeadSnapshot`] before writing mirrored or restored copies into local agent stores.
pub fn strip_snapshot_usage(snapshot: &mut HydratedHeadSnapshot) {
    for turn in &mut snapshot.turns {
        turn.usage = None;
    }
    for branch in &mut snapshot.extra_heads {
        for turn in &mut branch.turns {
            turn.usage = None;
        }
    }
}

fn ensure_metadata_object(existing: Option<Value>) -> Map<String, Value> {
    match existing {
        Some(Value::Object(map)) => map,
        Some(other) => {
            let mut map = Map::new();
            map.insert("value".to_string(), other);
            map
        }
        None => Map::new(),
    }
}

/// Converts an adapter [`ExportedTurn`] into a `huma_core::ingest::IngestTurn`, preserving
/// `native_turn_id` and `native_parent_turn_id` cleanly in `metadata`.
pub fn exported_turn_to_ingest_turn(turn: &ExportedTurn) -> IngestTurn {
    let native_id = turn
        .native_turn_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let native_parent_id = turn
        .native_parent_turn_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let metadata = if native_id.is_none() && native_parent_id.is_none() {
        turn.metadata.clone()
    } else {
        let mut map = ensure_metadata_object(turn.metadata.clone());
        if let Some(id) = native_id {
            map.entry(META_NATIVE_TURN_ID_KEY.to_string())
                .or_insert_with(|| Value::String(id.to_string()));
        }
        if let Some(pid) = native_parent_id {
            map.entry(META_NATIVE_PARENT_TURN_ID_KEY.to_string())
                .or_insert_with(|| Value::String(pid.to_string()));
        }
        Some(Value::Object(map))
    };

    IngestTurn {
        step_index: turn.step_index,
        role: turn.role,
        turn_type: turn.turn_type,
        content: turn.content.clone(),
        thinking: turn.thinking.clone(),
        tool_calls: turn.tool_calls.clone(),
        model: turn.model.clone(),
        status: turn.status,
        usage: turn.usage.clone(),
        code_provenance: turn.code_provenance.clone(),
        created_at: turn.created_at.clone(),
        metadata,
    }
}

impl From<&ExportedTurn> for IngestTurn {
    fn from(turn: &ExportedTurn) -> Self {
        exported_turn_to_ingest_turn(turn)
    }
}

impl From<ExportedTurn> for IngestTurn {
    fn from(turn: ExportedTurn) -> Self {
        exported_turn_to_ingest_turn(&turn)
    }
}

/// Converts an adapter [`ExportedArtifact`] into a `huma_core::ingest::IngestArtifact`.
pub fn exported_artifact_to_ingest_artifact(artifact: &ExportedArtifact) -> IngestArtifact {
    IngestArtifact {
        relative_path: artifact.relative_path.clone(),
        artifact_kind: artifact.artifact_kind,
        bytes: artifact.bytes.clone(),
        mime_type: artifact.mime_type.clone(),
    }
}

impl From<&ExportedArtifact> for IngestArtifact {
    fn from(artifact: &ExportedArtifact) -> Self {
        exported_artifact_to_ingest_artifact(artifact)
    }
}

impl From<ExportedArtifact> for IngestArtifact {
    fn from(artifact: ExportedArtifact) -> Self {
        IngestArtifact {
            relative_path: artifact.relative_path,
            artifact_kind: artifact.artifact_kind,
            bytes: artifact.bytes,
            mime_type: artifact.mime_type,
        }
    }
}

/// Converts an adapter [`ExportedSession`] into a ready-to-ingest [`IngestRequest`].
///
/// - Preserves per-turn `native_turn_id` and `native_parent_turn_id` in each turn's `metadata`.
/// - Preserves session-level `workspace_paths`, `code_commit_sha`, `code_branch`, `metadata`,
///   and artifact summaries in the first turn's `metadata["humaSession"]` (or in a lightweight
///   `.huma-native/huma/session-metadata.json` context artifact when `exported.turns` is empty).
/// - Uses `opts.source_mtime_ms` when set, falling back to `parse_timestamp_ms(&exported.updated_at)`.
pub fn exported_session_to_ingest_request(
    exported: &ExportedSession,
    opts: &IngestBridgeOptions,
) -> IngestRequest {
    let mut turns: Vec<IngestTurn> = exported
        .turns
        .iter()
        .map(exported_turn_to_ingest_turn)
        .collect();
    let mut artifacts: Vec<IngestArtifact> = exported
        .artifacts
        .iter()
        .map(exported_artifact_to_ingest_artifact)
        .collect();

    let session_meta = ExportedSessionMetadata::from_exported(exported);
    if !session_meta.is_empty() {
        if let Ok(meta_val) = serde_json::to_value(&session_meta) {
            if let Some(first_turn) = turns.first_mut() {
                let mut map = ensure_metadata_object(first_turn.metadata.take());
                map.insert(META_SESSION_METADATA_KEY.to_string(), meta_val);
                first_turn.metadata = Some(Value::Object(map));
            } else if !artifacts
                .iter()
                .any(|a| a.relative_path == BRIDGE_SESSION_METADATA_ARTIFACT_PATH)
            {
                if let Ok(bytes) = serde_json::to_vec(&meta_val) {
                    artifacts.push(IngestArtifact {
                        relative_path: BRIDGE_SESSION_METADATA_ARTIFACT_PATH.to_string(),
                        artifact_kind: ArtifactKind::Context,
                        bytes,
                        mime_type: Some("application/json".to_string()),
                    });
                }
            }
        }
    }

    let conversation_id = {
        let trimmed = exported.conversation_id.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    };
    let project_path = exported
        .project_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            exported
                .workspace_paths
                .iter()
                .map(|s| s.trim())
                .find(|s| !s.is_empty())
                .map(ToString::to_string)
        });

    let mut tags = Vec::new();
    let mut seen_tags = HashSet::new();
    for raw_tag in exported.tags.iter().chain(opts.extra_tags.iter()) {
        let trimmed = raw_tag.trim();
        if !trimmed.is_empty() && seen_tags.insert(trimmed.to_string()) {
            tags.push(trimmed.to_string());
        }
    }

    let source_mtime_ms = opts
        .source_mtime_ms
        .or_else(|| parse_timestamp_ms(&exported.updated_at));

    IngestRequest {
        org_id: opts.org_id.clone(),
        device_id: opts.device_id.clone(),
        owner_actor_id: opts.owner_actor_id.clone(),
        harness: exported.harness,
        conversation_id,
        title: exported.title.clone(),
        project_path,
        project_identity_override: opts.project_identity_override.clone(),
        resolve_project_options: opts.resolve_project_options.clone(),
        visibility: opts.visibility,
        tags,
        created_at: exported.created_at.clone(),
        updated_at: exported.updated_at.clone(),
        source_mtime_ms,
        turns,
        artifacts,
        context_markdown: exported.context_markdown.clone(),
        snapshot_kind: opts.snapshot_kind,
        checkpoint_name: opts.checkpoint_name.clone(),
    }
}

/// Converts a `huma_core::ingest::HydratedArtifactData` into a [`HydratedArtifact`].
pub fn hydrated_artifact_data_to_artifact(art: HydratedArtifactData) -> HydratedArtifact {
    HydratedArtifact {
        relative_path: art.relative_path,
        artifact_kind: art.artifact_kind,
        content_sha256: art.content_sha256,
        bytes: art.bytes,
        mime_type: art.mime_type,
        dlp_status: art.dlp_status,
    }
}

impl From<HydratedArtifactData> for HydratedArtifact {
    fn from(art: HydratedArtifactData) -> Self {
        hydrated_artifact_data_to_artifact(art)
    }
}

/// Converts a sibling `huma_core::ingest::HydratedHeadData` into a [`HydratedBranchHead`] for
/// tree-native multi-head harnesses such as `pi`.
pub fn hydrated_head_data_to_branch_head(data: HydratedHeadData) -> HydratedBranchHead {
    HydratedBranchHead {
        head: data.head,
        turns: data.turns,
    }
}

impl From<HydratedHeadData> for HydratedBranchHead {
    fn from(data: HydratedHeadData) -> Self {
        hydrated_head_data_to_branch_head(data)
    }
}

/// Converts `huma_core::ingest::HydratedHeadData` (plus optional sibling heads for Pi multi-head
/// tree restore) into a [`HydratedHeadSnapshot`] ready for [`crate::HarnessAdapter::restore_head`].
pub fn hydrated_head_data_to_snapshot(
    data: HydratedHeadData,
    additional_heads: Vec<HydratedHeadData>,
) -> AdapterResult<HydratedHeadSnapshot> {
    hydrated_head_data_to_snapshot_with_options(
        data,
        HydrateBridgeOptions::default().with_additional_heads(additional_heads),
    )
}

/// Configurable version of [`hydrated_head_data_to_snapshot`].
pub fn hydrated_head_data_to_snapshot_with_options(
    data: HydratedHeadData,
    opts: HydrateBridgeOptions,
) -> AdapterResult<HydratedHeadSnapshot> {
    let primary_session_id = data.session.session_id;
    let primary_head_id = data.head.head_id.clone();
    let harness = data.head.harness;

    let Some(snapshot) = data.snapshot else {
        return Err(AdapterError::RestoreFailed {
            harness,
            message: format!(
                "head '{}' of session '{}' has no SnapshotObject to restore",
                primary_head_id, primary_session_id
            ),
        });
    };

    let mut context_markdown = data.context_markdown;
    let mut artifacts = Vec::with_capacity(data.artifacts.len());
    for art in data.artifacts {
        let should_keep = if opts.include_unhydrated_artifacts {
            true
        } else {
            art.hydrated && art.dlp_status != DlpStatus::StrippedByPolicy
        };
        if !should_keep {
            continue;
        }
        if context_markdown.is_none()
            && art.artifact_kind == ArtifactKind::Context
            && art.relative_path == "context.md"
        {
            if let Ok(text) = String::from_utf8(art.bytes.clone()) {
                context_markdown = Some(text);
            }
        }
        artifacts.push(HydratedArtifact::from(art));
    }

    let mut extra_heads = Vec::new();
    let mut seen_head_ids = HashSet::new();
    seen_head_ids.insert(primary_head_id);

    for sibling in opts.additional_heads {
        if sibling.session.session_id != primary_session_id {
            return Err(AdapterError::RestoreFailed {
                harness,
                message: format!(
                    "additional head '{}' belongs to session '{}' instead of primary session '{}'",
                    sibling.head.head_id, sibling.session.session_id, primary_session_id
                ),
            });
        }
        if seen_head_ids.insert(sibling.head.head_id.clone()) {
            extra_heads.push(HydratedBranchHead::from(sibling));
        }
    }

    let mut out = HydratedHeadSnapshot {
        session: data.session,
        head: data.head,
        snapshot,
        turns: data.turns,
        artifacts,
        context_markdown,
        extra_heads,
    };
    if opts.strip_usage {
        strip_snapshot_usage(&mut out);
    }
    Ok(out)
}

impl TryFrom<HydratedHeadData> for HydratedHeadSnapshot {
    type Error = AdapterError;

    fn try_from(data: HydratedHeadData) -> Result<Self, Self::Error> {
        hydrated_head_data_to_snapshot(data, Vec::new())
    }
}

/// Extracts the preserved [`ExportedTurn::native_turn_id`] from a hydrated [`TurnObject`].
pub fn extract_native_turn_id(turn: &TurnObject) -> Option<&str> {
    turn.metadata
        .as_ref()
        .and_then(Value::as_object)
        .and_then(|m| m.get(META_NATIVE_TURN_ID_KEY))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// Extracts the preserved [`ExportedTurn::native_parent_turn_id`] from a hydrated [`TurnObject`].
pub fn extract_native_parent_turn_id(turn: &TurnObject) -> Option<&str> {
    turn.metadata
        .as_ref()
        .and_then(Value::as_object)
        .and_then(|m| m.get(META_NATIVE_PARENT_TURN_ID_KEY))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn extract_session_metadata_from_turns(turns: &[TurnObject]) -> Option<ExportedSessionMetadata> {
    // Search from newest to oldest so incremental updates supersede earlier metadata snapshots.
    for turn in turns.iter().rev() {
        if let Some(val) = turn
            .metadata
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|m| m.get(META_SESSION_METADATA_KEY))
        {
            if let Ok(parsed) = serde_json::from_value::<ExportedSessionMetadata>(val.clone()) {
                return Some(parsed);
            }
        }
    }
    None
}

/// Extracts preserved [`ExportedSessionMetadata`] from a [`HydratedHeadSnapshot`].
pub fn extract_session_metadata(snapshot: &HydratedHeadSnapshot) -> Option<ExportedSessionMetadata> {
    if let Some(meta) = extract_session_metadata_from_turns(&snapshot.turns) {
        return Some(meta);
    }
    snapshot
        .artifacts
        .iter()
        .find(|a| a.relative_path == BRIDGE_SESSION_METADATA_ARTIFACT_PATH)
        .and_then(|a| serde_json::from_slice::<ExportedSessionMetadata>(&a.bytes).ok())
}

/// Extracts preserved [`ExportedSessionMetadata`] directly from `huma_core::ingest::HydratedHeadData`.
pub fn extract_session_metadata_from_data(
    data: &HydratedHeadData,
) -> Option<ExportedSessionMetadata> {
    if let Some(meta) = extract_session_metadata_from_turns(&data.turns) {
        return Some(meta);
    }
    data.artifacts
        .iter()
        .find(|a| a.hydrated && a.relative_path == BRIDGE_SESSION_METADATA_ARTIFACT_PATH)
        .and_then(|a| serde_json::from_slice::<ExportedSessionMetadata>(&a.bytes).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use huma_core::ids::HarnessId;
    use huma_core::model::{TurnRole, TurnStatus, TurnType};
    use serde_json::json;

    #[test]
    fn exported_turn_preserves_native_ids_and_existing_metadata() {
        let turn = ExportedTurn {
            step_index: Some(1),
            role: TurnRole::Assistant,
            turn_type: TurnType::Message,
            content: "Hello".to_string(),
            thinking: Some("Reasoning".to_string()),
            tool_calls: Vec::new(),
            model: Some("claude-sonnet-4".to_string()),
            status: TurnStatus::Completed,
            usage: None,
            code_provenance: None,
            created_at: "2026-12-01T10:00:00.000Z".to_string(),
            native_turn_id: Some("uuid-turn-2".to_string()),
            native_parent_turn_id: Some("uuid-turn-1".to_string()),
            metadata: Some(json!({ "customFlag": true })),
        };

        let ingest_turn = IngestTurn::from(&turn);
        let meta = ingest_turn.metadata.as_ref().unwrap().as_object().unwrap();
        assert_eq!(meta.get("customFlag"), Some(&json!(true)));
        assert_eq!(meta.get(META_NATIVE_TURN_ID_KEY), Some(&json!("uuid-turn-2")));
        assert_eq!(
            meta.get(META_NATIVE_PARENT_TURN_ID_KEY),
            Some(&json!("uuid-turn-1"))
        );
    }

    #[test]
    fn exported_session_bridge_preserves_session_metadata_tags_and_mtime() {
        let exported = ExportedSession {
            harness: HarnessId::ClaudeCode,
            conversation_id: "conv-bridge-1".to_string(),
            title: "Bridge Unit Test".to_string(),
            project_path: None,
            workspace_paths: vec!["/Users/dev/code/app".to_string(), "/Users/dev/code/lib".to_string()],
            code_commit_sha: Some("deadbeef1234".to_string()),
            code_branch: Some("feat/bridge".to_string()),
            tags: vec!["claude-code".to_string()],
            created_at: "2026-12-01T10:00:00.000Z".to_string(),
            updated_at: "2026-12-01T10:05:00.000Z".to_string(),
            turns: vec![ExportedTurn {
                step_index: Some(1),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: "hi".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-01T10:00:00.000Z".to_string(),
                native_turn_id: Some("nt-1".to_string()),
                native_parent_turn_id: None,
                metadata: None,
            }],
            artifacts: vec![ExportedArtifact {
                relative_path: "plan.md".to_string(),
                artifact_kind: ArtifactKind::User,
                bytes: b"# Plan".to_vec(),
                mime_type: Some("text/markdown".to_string()),
                summary: Some("Implementation plan".to_string()),
            }],
            context_markdown: Some("# Context".to_string()),
            metadata: Some(json!({ "modelsUsed": ["claude-sonnet-4"] })),
        };

        let env = AdapterEnv::with_home("/Users/dev").with_macos(true);
        let opts = IngestBridgeOptions::for_device("macbook-pro")
            .with_adapter_env(&env)
            .with_extra_tags(["claude-code", "v2"]);

        let req = exported_session_to_ingest_request(&exported, &opts);
        assert_eq!(req.device_id, "macbook-pro");
        assert_eq!(req.project_path.as_deref(), Some("/Users/dev/code/app"));
        assert_eq!(req.tags, vec!["claude-code", "v2"]);
        assert_eq!(req.resolve_project_options.home_dir.as_deref(), Some("/Users/dev"));
        assert!(req.resolve_project_options.is_macos);
        assert!(req.source_mtime_ms.is_some());

        let turn0_meta = req.turns[0].metadata.as_ref().unwrap().as_object().unwrap();
        assert_eq!(turn0_meta.get(META_NATIVE_TURN_ID_KEY), Some(&json!("nt-1")));
        let session_meta: ExportedSessionMetadata =
            serde_json::from_value(turn0_meta.get(META_SESSION_METADATA_KEY).unwrap().clone())
                .unwrap();
        assert_eq!(
            session_meta.workspace_paths,
            vec!["/Users/dev/code/app", "/Users/dev/code/lib"]
        );
        assert_eq!(session_meta.code_commit_sha.as_deref(), Some("deadbeef1234"));
        assert_eq!(session_meta.code_branch.as_deref(), Some("feat/bridge"));
        assert_eq!(
            session_meta.artifact_summaries.get("plan.md").map(String::as_str),
            Some("Implementation plan")
        );
        assert_eq!(
            session_meta.metadata,
            Some(json!({ "modelsUsed": ["claude-sonnet-4"] }))
        );
    }

    #[test]
    fn strip_usage_clears_primary_and_sibling_branch_usage_only_when_enabled() {
        use huma_core::hlc::Hlc;
        use huma_core::ids::{ContentHash, HeadId, OrgId, ProjectId, SessionId};
        use huma_core::model::{
            HeadStatus, Session, SessionHead, SessionVisibility, SnapshotKind, SnapshotObject,
            TokenUsage,
        };
        use std::str::FromStr;

        let sid = SessionId::from_str("01a22f7e-40c8-7d75-bcaf-b361f1df1e6a").unwrap();
        let pid = ProjectId::new("dir-1234567890ab").unwrap();
        let hlc = Hlc::new(1_796_089_523_000, 0, [0u8; 8]).unwrap();
        let tip = ContentHash::from_bytes([0x11; 32]);
        let snap_hash = ContentHash::from_bytes([0x22; 32]);
        let make_turn = |byte: u8| TurnObject {
            turn_hash: ContentHash::from_bytes([byte; 32]),
            session_id: sid,
            parent_turn_ids: Vec::new(),
            seq_hint: 1,
            step_index: Some(1),
            role: TurnRole::Assistant,
            turn_type: TurnType::Message,
            source_harness: HarnessId::Antigravity,
            source_device: "mac-a".to_string(),
            model: Some("gemini-4-neon-xhigh".to_string()),
            status: TurnStatus::Completed,
            code_provenance: None,
            usage: Some(TokenUsage {
                input_tokens: Some(12_000),
                output_tokens: Some(450),
                cache_read_tokens: Some(900_000),
                total_tokens: Some(912_450),
            }),
            content: "Answer body".to_string(),
            thinking: None,
            tool_calls: Vec::new(),
            pack_hash: None,
            dlp_redactions: 0,
            created_at: "2026-12-01T10:00:00.000Z".to_string(),
            hlc,
            metadata: None,
        };
        let make_data = |branch: &str, byte: u8| {
            let hid = HeadId::new("mac-a", HarnessId::Antigravity, branch);
            HydratedHeadData {
                session: Session {
                    session_id: sid,
                    org_id: OrgId::local(),
                    project_id: pid.clone(),
                    display_slug: "demo".to_string(),
                    title: "Demo".to_string(),
                    title_hlc: hlc,
                    origin_harness: HarnessId::Antigravity,
                    origin_conversation_id: Some("conv-1".to_string()),
                    origin_device_id: "mac-a".to_string(),
                    visibility: SessionVisibility::Private,
                    visibility_hlc: hlc,
                    archived: false,
                    archived_hlc: hlc,
                    created_at: "2026-12-01T10:00:00.000Z".to_string(),
                    updated_hlc: hlc,
                },
                head: SessionHead {
                    session_id: sid,
                    head_id: hid.clone(),
                    owner_device_id: "mac-a".to_string(),
                    owner_actor_id: None,
                    harness: HarnessId::Antigravity,
                    source_conversation_id: Some("conv-1".to_string()),
                    head_snapshot_hash: Some(snap_hash.clone()),
                    tip_turn_hash: Some(tip.clone()),
                    forked_from: None,
                    status: HeadStatus::Active,
                    turn_count: 1,
                    artifact_count: 0,
                    has_native_mirror: false,
                    native_mirror_hydrated: false,
                    native_mirror_redacted: false,
                    last_turn_at: Some("2026-12-01T10:00:00.000Z".to_string()),
                    updated_hlc: hlc,
                },
                snapshot: Some(SnapshotObject {
                    snapshot_hash: snap_hash.clone(),
                    session_id: sid,
                    head_id: hid,
                    parent_snapshot_hash: None,
                    tip_turn_hash: Some(tip.clone()),
                    snapshot_kind: SnapshotKind::Auto,
                    checkpoint_name: None,
                    context_blob_sha256: None,
                    artifacts: Vec::new(),
                    pack_hash: None,
                    created_at: "2026-12-01T10:00:00.000Z".to_string(),
                    hlc,
                }),
                turns: vec![make_turn(byte)],
                artifacts: Vec::new(),
                context_markdown: None,
            }
        };

        // Default preserves usage for lossless adapter round-trips.
        let kept = hydrated_head_data_to_snapshot_with_options(
            make_data("main", 0x11),
            HydrateBridgeOptions::default().with_additional_heads(vec![make_data("fork-1", 0x33)]),
        )
        .unwrap();
        assert!(kept.turns[0].usage.is_some());
        assert!(kept.extra_heads[0].turns[0].usage.is_some());

        // `with_strip_usage(true)` clears usage on both primary & sibling heads while preserving model/content.
        let stripped = hydrated_head_data_to_snapshot_with_options(
            make_data("main", 0x11),
            HydrateBridgeOptions::default()
                .with_additional_heads(vec![make_data("fork-1", 0x33)])
                .with_strip_usage(true),
        )
        .unwrap();
        assert!(stripped.turns[0].usage.is_none());
        assert!(stripped.extra_heads[0].turns[0].usage.is_none());
        assert_eq!(
            stripped.turns[0].model.as_deref(),
            Some("gemini-4-neon-xhigh")
        );
        assert_eq!(stripped.turns[0].content, "Answer body");
    }
}
