//! Dual Enterprise Catalog Database Drivers (`SqliteCatalogStore` & `PostgresCatalogStore`).

pub mod postgres;
pub mod sqlite;

pub use postgres::{PostgresCatalogStore, MIGRATION_0001_SERVER_POSTGRES};
pub use sqlite::{SqliteCatalogStore, MIGRATION_0001_SERVER_SQLITE};

use crate::audit::{AuditLogEntry, NewAuditEntry};
use crate::auth::{Principal, ProjectScope, RbacGrantRecord, Role, TokenRecord};
use crate::error::ServerResult;
use crate::kms::KmsKekRecord;
use crate::presign::ObjectKind;
use crate::sse::SseChangeEvent;
use huma_core::hlc::Hlc;
use huma_core::ids::{ContentHash, HarnessId, HeadId, OrgId, ProjectId, SessionId};
use huma_core::model::{EncTier, HwalEvent, TurnRole, VaultKeyMeta};
use huma_storage::{PullBatch, PushAck};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Object presence metadata passed alongside `POST /v2/sync/push`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredObjectInput {
    pub kind: ObjectKind,
    pub hash: ContentHash,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub object_key: Option<String>,
}

/// Optional Enterprise KMS searchable turn & PR↔Session code provenance payload submitted on push.
///
/// **Zero-Knowledge Privacy Guard**: strictly ignored and NEVER persisted or indexed for projects
/// configured with `EncTier::E2eePassphrase` or `EncTier::E2eeX25519`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchableTurnInput {
    pub project_id: ProjectId,
    pub session_id: SessionId,
    pub head_id: HeadId,
    pub turn_hash: ContentHash,
    pub role: TurnRole,
    pub source_harness: HarnessId,
    pub content_text: String,
    #[serde(default)]
    pub code_commit_sha: Option<String>,
    #[serde(default)]
    pub code_branch: Option<String>,
    #[serde(default)]
    pub pr_url: Option<String>,
    pub created_at: String,
    pub hlc: Hlc,
}

/// HTTP request payload for `POST /v2/sync/push`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushRequest {
    pub writer_device_id: String,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub events: Vec<HwalEvent>,
    #[serde(default)]
    pub objects: Vec<RegisteredObjectInput>,
    #[serde(default)]
    pub enc_tier: Option<EncTier>,
    #[serde(default)]
    pub searchable_turns: Vec<SearchableTurnInput>,
}

/// Validated transactional push input passed to [`CatalogStore::commit_push`].
#[derive(Debug, Clone)]
pub struct PushCommitInput {
    pub org_id: OrgId,
    pub actor_id: String,
    pub writer_device_id: String,
    pub default_project_id: Option<ProjectId>,
    pub write_scope: ProjectScope,
    pub is_org_admin: bool,
    pub events: Vec<HwalEvent>,
    pub objects: Vec<RegisteredObjectInput>,
    pub enc_tier: Option<EncTier>,
    pub searchable_turns: Vec<SearchableTurnInput>,
    pub object_key_prefix: String,
}

/// Result returned by [`CatalogStore::commit_push`].
#[derive(Debug, Clone)]
pub struct PushCommitResult {
    pub ack: PushAck,
    pub sse_events: Vec<SseChangeEvent>,
    pub audit_seq: u64,
}

/// Query parameters for [`CatalogStore::pull_events`].
#[derive(Debug, Clone)]
pub struct PullQuery {
    pub org_id: OrgId,
    pub project_scope: ProjectScope,
    pub project_id: Option<ProjectId>,
    pub after_seq: u64,
    pub limit: usize,
}

/// Query parameters for [`CatalogStore::search`].
#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub org_id: OrgId,
    pub project_scope: ProjectScope,
    pub project_id: Option<ProjectId>,
    pub query: String,
    pub limit: usize,
}

/// Session hit returned by `GET /v2/search` (Enterprise KMS projects only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerSessionSearchHit {
    pub project_id: ProjectId,
    pub session_id: SessionId,
    pub title: String,
    pub display_slug: String,
    pub origin_harness: String,
    pub updated_hlc: String,
    pub score: f64,
}

/// Turn hit returned by `GET /v2/search` (Enterprise KMS projects only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerTurnSearchHit {
    pub project_id: ProjectId,
    pub session_id: SessionId,
    pub head_id: HeadId,
    pub turn_hash: ContentHash,
    pub role: String,
    pub source_harness: String,
    pub content_preview: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_commit_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    pub created_at: String,
    pub score: f64,
}

/// Response body returned by `GET /v2/search`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub query: String,
    pub sessions: Vec<ServerSessionSearchHit>,
    pub turns: Vec<ServerTurnSearchHit>,
    pub used_fts: bool,
}

/// Query parameters for [`CatalogStore::export_trajectories`].
#[derive(Debug, Clone)]
pub struct TrajectoryExportQuery {
    pub org_id: OrgId,
    pub project_scope: ProjectScope,
    pub project_id: Option<ProjectId>,
    pub limit: usize,
}

/// Turn entry nested inside an exported JSONL enterprise trajectory record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrajectoryTurn {
    pub turn_hash: ContentHash,
    pub role: String,
    pub source_harness: String,
    pub content_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_commit_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    pub created_at: String,
    pub hlc: String,
}

/// Single JSONL line emitted by `GET /v2/export/trajectories` linking PR↔Session provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrajectoryRecord {
    pub org_id: OrgId,
    pub project_id: ProjectId,
    pub session_id: SessionId,
    pub head_id: HeadId,
    pub title: String,
    pub harness: String,
    pub owner_device_id: String,
    pub snapshot_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tip_turn_hash: Option<String>,
    pub pack_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_commit_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    pub server_seq: u64,
    pub updated_at: String,
    pub turns: Vec<TrajectoryTurn>,
}

/// Async catalog persistence trait implemented by both [`SqliteCatalogStore`] and [`PostgresCatalogStore`].
#[async_trait::async_trait]
pub trait CatalogStore: Send + Sync {
    /// Returns `"sqlite"` or `"postgres"`.
    fn driver_name(&self) -> &'static str;

    /// Verifies the underlying database connection is reachable.
    async fn health_check(&self) -> ServerResult<()>;

    // -- Auth & RBAC --
    async fn upsert_token(&self, record: TokenRecord) -> ServerResult<()>;
    async fn revoke_token_by_actor(&self, org_id: &OrgId, actor_id: &str) -> ServerResult<usize>;
    async fn upsert_rbac_grant(&self, grant: RbacGrantRecord) -> ServerResult<()>;
    async fn revoke_rbac_grant(
        &self,
        org_id: &OrgId,
        actor_id: &str,
        project_id: &str,
        role: Option<Role>,
    ) -> ServerResult<usize>;
    async fn authenticate_token_hash(&self, token_hash: &str) -> ServerResult<Option<Principal>>;

    // -- Projects & Encryption Tier --
    async fn set_project_enc_tier(
        &self,
        org_id: &OrgId,
        project_id: &ProjectId,
        name: Option<&str>,
        enc_tier: EncTier,
    ) -> ServerResult<()>;
    async fn get_project_enc_tier(
        &self,
        org_id: &OrgId,
        project_id: &ProjectId,
    ) -> ServerResult<Option<EncTier>>;

    // -- Object Presence Registry (Project-Scoped Presign Dedup & Authorization) --
    async fn check_objects_present(
        &self,
        org_id: &OrgId,
        project_id: Option<&ProjectId>,
        items: &[(ObjectKind, ContentHash)],
    ) -> ServerResult<HashSet<(ObjectKind, ContentHash)>>;

    // -- Zero-Knowledge E2EE Wrapped Vault Key Registry (Multi-Device Passphrase Sync) --
    async fn get_e2ee_vault_key(
        &self,
        org_id: &OrgId,
        scope_key: &str,
    ) -> ServerResult<Option<VaultKeyMeta>>;
    async fn put_or_get_e2ee_vault_key(
        &self,
        org_id: &OrgId,
        scope_key: &str,
        meta: VaultKeyMeta,
        actor_id: &str,
    ) -> ServerResult<(VaultKeyMeta, bool)>;

    // -- Transactional Sync Push & Incremental Pull --
    async fn commit_push(&self, input: PushCommitInput) -> ServerResult<PushCommitResult>;
    async fn pull_events(&self, query: PullQuery) -> ServerResult<PullBatch>;

    // -- Global Full-Text Search (Enterprise KMS projects only) --
    async fn search(&self, query: SearchQuery) -> ServerResult<SearchResponse>;

    // -- Enterprise KMS Storage --
    async fn ensure_active_kek(
        &self,
        org_id: &OrgId,
        kek_ref: &str,
        kek_material_b64: &str,
    ) -> ServerResult<KmsKekRecord>;
    async fn get_kek(&self, org_id: &OrgId, kek_ref: &str) -> ServerResult<Option<KmsKekRecord>>;
    async fn shred_kek(
        &self,
        org_id: &OrgId,
        kek_ref: &str,
        actor_id: &str,
        reason: Option<&str>,
    ) -> ServerResult<bool>;
    async fn list_vault_keys_for_scope(
        &self,
        org_id: &OrgId,
        scope_type: &str,
        scope_id: &str,
    ) -> ServerResult<Vec<VaultKeyMeta>>;
    async fn get_vault_key(
        &self,
        org_id: &OrgId,
        key_id: &str,
    ) -> ServerResult<Option<VaultKeyMeta>>;
    async fn insert_rotated_vault_key(
        &self,
        org_id: &OrgId,
        meta: VaultKeyMeta,
    ) -> ServerResult<Option<String>>;
    async fn revoke_vault_key(&self, org_id: &OrgId, key_id: &str) -> ServerResult<bool>;
    async fn revoke_kms_principal(
        &self,
        org_id: &OrgId,
        actor_id: &str,
        kek_ref: &str,
        revoked_by: &str,
        reason: Option<&str>,
    ) -> ServerResult<()>;
    async fn is_kms_principal_revoked(
        &self,
        org_id: &OrgId,
        actor_id: &str,
        kek_ref: &str,
    ) -> ServerResult<bool>;

    // -- Verifiable Hash-Chained Audit Log --
    async fn append_audit(&self, entry: NewAuditEntry) -> ServerResult<AuditLogEntry>;
    async fn list_audit(
        &self,
        org_id: &OrgId,
        after_seq: u64,
        limit: usize,
    ) -> ServerResult<Vec<AuditLogEntry>>;

    // -- Enterprise Trajectory Dataset Export --
    async fn export_trajectories(
        &self,
        query: TrajectoryExportQuery,
    ) -> ServerResult<Vec<TrajectoryRecord>>;
}

/// Helper to build the canonical sharded S3 object key for a stored object.
pub(crate) fn canonical_object_key(
    prefix: &str,
    org_id: &OrgId,
    kind: ObjectKind,
    hash: &ContentHash,
) -> String {
    let rel = format!(
        "orgs/{}/v2/objects/{}/{}/{}.{}",
        org_id.as_str(),
        kind.dir_name(),
        hash.prefix2(),
        hash.as_str(),
        kind.extension()
    );
    let clean = prefix.trim().trim_matches('/');
    if clean.is_empty() {
        rel
    } else {
        format!("{clean}/{rel}")
    }
}

/// Extracts the target `ProjectId` of an [`HwalEvent`] when directly carried in its payload.
pub(crate) fn event_project_id(ev: &HwalEvent) -> Option<&ProjectId> {
    match &ev.payload {
        huma_core::model::HwalEventPayload::ProjectUpsert { project_id, .. }
        | huma_core::model::HwalEventPayload::SessionUpsert { project_id, .. }
        | huma_core::model::HwalEventPayload::HeadAdvance { project_id, .. } => Some(project_id),
        huma_core::model::HwalEventPayload::TagDelta { .. } => None,
    }
}
