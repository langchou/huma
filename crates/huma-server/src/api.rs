//! Complete HTTP/SSE Control Plane Router (`/v2/...`) for `huma-server`.

use crate::audit::{verify_audit_chain, AuditChainVerification, AuditLogEntry, NewAuditEntry};
use crate::auth::{
    extract_bearer_token, hash_bearer_token, Principal, RbacGrantRecord, Role, TokenRecord,
};
use crate::error::{ServerError, ServerResult};
use crate::kms::{
    KmsRevokeRequest, KmsRevokeResponse, KmsRotateRequest, KmsRotateResponse, KmsUnwrapRequest,
    KmsUnwrapResponse, ServerKmsService,
};
use crate::presign::{
    ObjectKind, PresignDirection, PresignRequest, PresignResponse, PresignSigner,
    PresignedObjectResult,
};
use crate::sse::SseHub;
use crate::store::{
    CatalogStore, PullQuery, PushCommitInput, PushRequest, SearchQuery, SearchResponse,
    TrajectoryExportQuery,
};
use crate::SERVER_PROTOCOL_VERSION;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::routing::post;
use axum::{Json, Router};
use chrono::{SecondsFormat, Utc};
use huma_core::ids::{OrgId, ProjectId};
use huma_core::model::{EncTier, HwalEventPayload, VaultKeyMeta};
use huma_storage::{PullBatch, PushAck, RemoteKind, VerifyReport};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Instant;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;

/// Shared application state wired into the Axum router.
#[derive(Clone)]
pub struct ServerState {
    pub store: Arc<dyn CatalogStore>,
    pub presigner: PresignSigner,
    pub kms: ServerKmsService,
    pub sse: SseHub,
    pub object_key_prefix: String,
    /// Invalidatable in-memory auth lookup cache (`token_hash -> Principal`) for low-latency writes.
    auth_cache: Arc<RwLock<HashMap<String, Principal>>>,
}

impl ServerState {
    pub fn new(
        store: Arc<dyn CatalogStore>,
        presigner: PresignSigner,
        object_key_prefix: String,
        sse_capacity: usize,
    ) -> Self {
        let kms = ServerKmsService::new(Arc::clone(&store));
        let sse = SseHub::new(sse_capacity);
        Self {
            store,
            presigner,
            kms,
            sse,
            object_key_prefix,
            auth_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Clears the auth cache immediately (called after every token/RBAC/revocation mutation).
    pub fn invalidate_auth_cache(&self) {
        if let Ok(mut guard) = self.auth_cache.write() {
            guard.clear();
        }
    }

    /// Seeds or updates a Bearer token and optional per-project grants directly via the store
    /// (used at startup for `HUMA_SERVER_ADMIN_TOKEN` and in embedded/test setups).
    pub async fn seed_principal(
        &self,
        raw_token: &str,
        actor_id: impl Into<String>,
        org_id: OrgId,
        roles: Vec<Role>,
        project_grants: Vec<(String, Role)>,
    ) -> ServerResult<()> {
        let actor = actor_id.into();
        let now = now_iso8601_utc();
        self.store
            .upsert_token(TokenRecord {
                token_hash: hash_bearer_token(raw_token),
                actor_id: actor.clone(),
                org_id: org_id.clone(),
                roles,
                revoked: false,
                created_at: now.clone(),
                revoked_at: None,
            })
            .await?;

        for (project_id, role) in project_grants {
            self.store
                .upsert_rbac_grant(RbacGrantRecord {
                    org_id: org_id.clone(),
                    actor_id: actor.clone(),
                    project_id,
                    role,
                    revoked: false,
                    granted_by: "system".to_string(),
                    created_at: now.clone(),
                    revoked_at: None,
                })
                .await?;
        }
        self.invalidate_auth_cache();
        Ok(())
    }

    /// Authenticates an incoming HTTP request from `Authorization: Bearer <token>` or `X-API-Key`.
    pub async fn authenticate(&self, headers: &HeaderMap) -> ServerResult<Principal> {
        let raw_token = extract_bearer_token(headers)?;
        let token_hash = hash_bearer_token(&raw_token);

        if let Ok(cache) = self.auth_cache.read() {
            if let Some(p) = cache.get(&token_hash) {
                return Ok(p.clone());
            }
        }

        let principal = self
            .store
            .authenticate_token_hash(&token_hash)
            .await?
            .ok_or_else(|| {
                ServerError::Unauthorized("invalid or revoked bearer token".to_string())
            })?;

        if let Ok(mut cache) = self.auth_cache.write() {
            cache.insert(token_hash, principal.clone());
        }

        Ok(principal)
    }
}

/// Constructs the complete Huma Server v2 Axum [`Router`].
pub fn build_router(state: ServerState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    Router::new()
        // Health
        .route("/v2/health", get(handle_health))
        // Enterprise presigned object plane (direct S3/R2/MinIO/OSS handoff)
        .route("/v2/objects/presign", post(handle_presign))
        // Core sync & real-time SSE control plane
        .route("/v2/sync/push", post(handle_sync_push))
        .route("/v2/sync/pull", get(handle_sync_pull))
        .route("/v2/sync/stream", get(handle_sync_stream))
        // Global FTS5/tsvector search (Enterprise KMS projects only)
        .route("/v2/search", get(handle_search))
        // Enterprise KMS unwrap
        .route("/v2/kms/unwrap", post(handle_kms_unwrap))
        // Zero-Knowledge E2EE wrapped vault key sync (Argon2id salt + AES-GCM wrapped DEK only)
        .route(
            "/v2/vault/key",
            get(handle_get_vault_key).put(handle_put_vault_key),
        )
        // Enterprise trajectory JSONL export (PR<->Session provenance)
        .route("/v2/export/trajectories", get(handle_export_trajectories))
        // Admin governance endpoints
        .route("/v2/admin/audit", get(handle_admin_audit))
        .route("/v2/admin/rbac/grants", post(handle_admin_rbac_grants))
        .route("/v2/admin/projects", post(handle_admin_projects))
        .route("/v2/admin/kms/rotate", post(handle_admin_kms_rotate))
        .route("/v2/admin/kms/revoke", post(handle_admin_kms_revoke))
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

// ---------------------------------------------------------------------------
// Query & Admin DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullQueryParams {
    pub project_id: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamQueryParams {
    pub project_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchQueryParams {
    pub q: String,
    pub project_id: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditQueryParams {
    pub after_seq: Option<u64>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditLogResponse {
    pub org_id: OrgId,
    pub entries: Vec<AuditLogEntry>,
    pub verification: AuditChainVerification,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrajectoryExportParams {
    pub project_id: Option<String>,
    pub limit: Option<usize>,
}

/// Request body for `POST /v2/admin/rbac/grants`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminRbacGrantRequest {
    pub actor_id: String,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default)]
    pub org_roles: Option<Vec<Role>>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub role: Option<Role>,
    #[serde(default)]
    pub revoke: bool,
    #[serde(default)]
    pub revoke_token: bool,
}

/// Response body for `POST /v2/admin/rbac/grants`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminRbacGrantResponse {
    pub ok: bool,
    pub org_id: OrgId,
    pub actor_id: String,
    pub affected_grants: usize,
    pub revoked_tokens: usize,
    pub audit_seq: u64,
}

/// Request body for `POST /v2/admin/projects` (configure encryption tier / metadata).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminProjectRequest {
    pub project_id: ProjectId,
    #[serde(default)]
    pub name: Option<String>,
    pub enc_tier: EncTier,
}

/// Response body for `POST /v2/admin/projects`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminProjectResponse {
    pub ok: bool,
    pub org_id: OrgId,
    pub project_id: ProjectId,
    pub enc_tier: EncTier,
    pub audit_seq: u64,
}

/// Query parameters for `GET /v2/vault/key`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultKeyQueryParams {
    pub scope_key: Option<String>,
    pub project_id: Option<String>,
}

/// Response body for `GET /v2/vault/key`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultKeyGetResponse {
    pub org_id: OrgId,
    pub scope_key: String,
    pub vault_key: Option<VaultKeyMeta>,
}

/// Request body for `PUT /v2/vault/key`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultKeyPutRequest {
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    pub scope_key: String,
    pub vault_key: VaultKeyMeta,
}

/// Response body for `PUT /v2/vault/key`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultKeyPutResponse {
    pub org_id: OrgId,
    pub scope_key: String,
    pub vault_key: VaultKeyMeta,
    pub created: bool,
}

// ---------------------------------------------------------------------------
// Endpoint Handlers
// ---------------------------------------------------------------------------

async fn handle_health(State(state): State<ServerState>) -> ServerResult<Json<VerifyReport>> {
    let start = Instant::now();
    let check = state.store.health_check().await;
    let latency_ms = start.elapsed().as_millis() as u64;

    match check {
        Ok(()) => Ok(Json(VerifyReport {
            ok: true,
            kind: RemoteKind::HumaServer,
            latency_ms,
            supports_conditional_put: true,
            details: Some(format!(
                "huma-server v{} healthy (driver={})",
                SERVER_PROTOCOL_VERSION,
                state.store.driver_name()
            )),
        })),
        Err(err) => Ok(Json(VerifyReport {
            ok: false,
            kind: RemoteKind::HumaServer,
            latency_ms,
            supports_conditional_put: true,
            details: Some(err.to_string()),
        })),
    }
}

async fn handle_presign(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<PresignRequest>,
) -> ServerResult<Json<PresignResponse>> {
    let principal = state.authenticate(&headers).await?;
    if let Some(ref requested_org) = req.org_id {
        principal.require_org(requested_org)?;
    }

    let lookup_pairs: Vec<(ObjectKind, huma_core::ids::ContentHash)> = req
        .objects
        .iter()
        .map(|o| (o.kind, o.hash.clone()))
        .collect();

    let present = match req.direction {
        PresignDirection::Put => {
            principal.require_project_write(req.project_id.as_str())?;
            // Strictly scope `alreadyPresent` to (org_id, req.project_id) to eliminate any
            // cross-project existence oracle while preserving full same-project instant dedup.
            state
                .store
                .check_objects_present(&principal.org_id, Some(&req.project_id), &lookup_pairs)
                .await?
        }
        PresignDirection::Get => {
            principal.require_project_read(req.project_id.as_str())?;
            // Non-admin callers may ONLY presign GET for objects referenced by `req.project_id`.
            // OrgAdmin may presign GET for any object belonging to any project within `principal.org_id`.
            let scope_pid = if principal.is_org_admin() {
                None
            } else {
                Some(&req.project_id)
            };
            let found = state
                .store
                .check_objects_present(&principal.org_id, scope_pid, &lookup_pairs)
                .await?;
            for (kind, hash) in &lookup_pairs {
                if !found.contains(&(*kind, hash.clone())) {
                    return Err(ServerError::Forbidden(format!(
                        "actor '{}' is not authorized to presign GET {}:{} for project '{}'",
                        principal.actor_id,
                        kind.as_str(),
                        hash,
                        req.project_id
                    )));
                }
            }
            found
        }
    };

    let ttl = req
        .expires_in_secs
        .unwrap_or_else(|| state.presigner.default_ttl_secs());
    let mut deduped_count = 0usize;
    let mut items = Vec::with_capacity(req.objects.len());

    for obj in req.objects {
        let already_present = present.contains(&(obj.kind, obj.hash.clone()));
        let object_key = state
            .presigner
            .object_key_for(&principal.org_id, obj.kind, &obj.hash);

        if req.direction == PresignDirection::Put && already_present {
            deduped_count += 1;
            items.push(PresignedObjectResult {
                kind: obj.kind,
                hash: obj.hash,
                object_key,
                already_present: true,
                url: None,
                method: None,
            });
        } else {
            let url = state
                .presigner
                .presign(req.direction, &object_key, Some(ttl))?;
            items.push(PresignedObjectResult {
                kind: obj.kind,
                hash: obj.hash,
                object_key,
                already_present,
                url: Some(url),
                method: Some(req.direction.http_method().to_string()),
            });
        }
    }

    let _ = state
        .store
        .append_audit(NewAuditEntry {
            org_id: principal.org_id.to_string(),
            actor_id: principal.actor_id,
            action: "objects.presign".to_string(),
            resource_type: "project".to_string(),
            resource_id: req.project_id.to_string(),
            outcome: "allow".to_string(),
            details_json: serde_json::json!({
                "direction": req.direction.http_method(),
                "requested": items.len(),
                "deduped": deduped_count,
            })
            .to_string(),
            created_at: now_iso8601_utc(),
        })
        .await?;

    Ok(Json(PresignResponse {
        org_id: principal.org_id,
        project_id: req.project_id,
        direction: req.direction,
        expires_in_secs: ttl,
        items,
        deduped_count,
    }))
}

async fn handle_sync_push(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<PushRequest>,
) -> ServerResult<Json<PushAck>> {
    let principal = state.authenticate(&headers).await?;

    if req.writer_device_id.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "writerDeviceId cannot be empty".to_string(),
        ));
    }

    // Strict tenant and per-project RBAC validation across every event & searchable turn
    if let Some(ref default_pid) = req.project_id {
        principal.require_project_write(default_pid.as_str())?;
    }

    for ev in &req.events {
        match &ev.payload {
            HwalEventPayload::ProjectUpsert {
                org_id, project_id, ..
            } => {
                principal.require_org(org_id)?;
                principal.require_project_write(project_id.as_str())?;
            }
            HwalEventPayload::SessionUpsert { project_id, .. }
            | HwalEventPayload::HeadAdvance { project_id, .. } => {
                principal.require_project_write(project_id.as_str())?;
            }
            HwalEventPayload::TagDelta { .. } => {
                if let Some(ref pid) = req.project_id {
                    principal.require_project_write(pid.as_str())?;
                } else if !principal.is_org_admin() {
                    return Err(ServerError::BadRequest(
                        "tag_delta push requires top-level projectId for RBAC validation"
                            .to_string(),
                    ));
                }
            }
        }
    }

    for turn in &req.searchable_turns {
        principal.require_project_write(turn.project_id.as_str())?;
    }

    if req.events.is_empty() && req.searchable_turns.is_empty() && req.project_id.is_none() {
        return Err(ServerError::BadRequest(
            "object-only push requires top-level projectId".to_string(),
        ));
    }

    let write_scope = principal.project_write_scope();
    let is_org_admin = principal.is_org_admin();

    let result = state
        .store
        .commit_push(PushCommitInput {
            org_id: principal.org_id,
            actor_id: principal.actor_id,
            writer_device_id: req.writer_device_id,
            default_project_id: req.project_id,
            write_scope,
            is_org_admin,
            events: req.events,
            objects: req.objects,
            enc_tier: req.enc_tier,
            searchable_turns: req.searchable_turns,
            object_key_prefix: state.object_key_prefix.clone(),
        })
        .await?;

    state.sse.publish_all(result.sse_events);

    Ok(Json(result.ack))
}

async fn handle_sync_pull(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(params): Query<PullQueryParams>,
) -> ServerResult<Json<PullBatch>> {
    let principal = state.authenticate(&headers).await?;

    let project_id = match params.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let pid = ProjectId::new(raw)?;
            principal.require_project_read(pid.as_str())?;
            Some(pid)
        }
        None => None,
    };

    let after_seq = match params.cursor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) => c.parse::<u64>().map_err(|_| {
            ServerError::BadRequest(format!("invalid numeric server_seq cursor: '{c}'"))
        })?,
        None => 0,
    };

    let limit = params.limit.unwrap_or(200).clamp(1, 5000);
    let batch = state
        .store
        .pull_events(PullQuery {
            org_id: principal.org_id.clone(),
            project_scope: principal.readable_projects(),
            project_id,
            after_seq,
            limit,
        })
        .await?;

    Ok(Json(batch))
}

async fn handle_sync_stream(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(params): Query<StreamQueryParams>,
) -> ServerResult<impl IntoResponse> {
    let principal = state.authenticate(&headers).await?;

    let project_filter = match params.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let pid = ProjectId::new(raw)?;
            principal.require_project_read(pid.as_str())?;
            Some(pid)
        }
        None => None,
    };

    Ok(state.sse.subscribe_filtered(principal, project_filter))
}

async fn handle_search(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(params): Query<SearchQueryParams>,
) -> ServerResult<Json<SearchResponse>> {
    let principal = state.authenticate(&headers).await?;

    let project_id = match params.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let pid = ProjectId::new(raw)?;
            principal.require_project_read(pid.as_str())?;
            Some(pid)
        }
        None => None,
    };

    let limit = params.limit.unwrap_or(50).clamp(1, 200);
    let results = state
        .store
        .search(SearchQuery {
            org_id: principal.org_id.clone(),
            project_scope: principal.readable_projects(),
            project_id,
            query: params.q,
            limit,
        })
        .await?;

    Ok(Json(results))
}

async fn handle_admin_audit(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(params): Query<AuditQueryParams>,
) -> ServerResult<Json<AuditLogResponse>> {
    let principal = state.authenticate(&headers).await?;
    principal.require_audit_read()?;

    let after_seq = params.after_seq.unwrap_or(0);
    let limit = params.limit.unwrap_or(500).clamp(1, 5000);
    let entries = state
        .store
        .list_audit(&principal.org_id, after_seq, limit)
        .await?;
    let verification = verify_audit_chain(&entries);

    Ok(Json(AuditLogResponse {
        org_id: principal.org_id,
        entries,
        verification,
    }))
}

async fn handle_admin_rbac_grants(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<AdminRbacGrantRequest>,
) -> ServerResult<Json<AdminRbacGrantResponse>> {
    let admin = state.authenticate(&headers).await?;
    admin.require_org_admin()?;

    let target_actor = req.actor_id.trim();
    if target_actor.is_empty() {
        return Err(ServerError::BadRequest(
            "actorId cannot be empty".to_string(),
        ));
    }

    let now = now_iso8601_utc();
    let mut affected_grants = 0usize;
    let mut revoked_tokens = 0usize;

    if let Some(ref raw_token) = req.bearer_token {
        if raw_token.trim().is_empty() {
            return Err(ServerError::BadRequest(
                "bearerToken cannot be empty".to_string(),
            ));
        }
        state
            .store
            .upsert_token(TokenRecord {
                token_hash: hash_bearer_token(raw_token),
                actor_id: target_actor.to_string(),
                org_id: admin.org_id.clone(),
                roles: req.org_roles.clone().unwrap_or_default(),
                revoked: req.revoke_token,
                created_at: now.clone(),
                revoked_at: if req.revoke_token {
                    Some(now.clone())
                } else {
                    None
                },
            })
            .await?;
    } else if req.revoke_token {
        revoked_tokens = state
            .store
            .revoke_token_by_actor(&admin.org_id, target_actor)
            .await?;
    }

    if let Some(ref pid) = req.project_id {
        let pid_trimmed = pid.trim();
        if pid_trimmed.is_empty() {
            return Err(ServerError::BadRequest(
                "projectId cannot be empty".to_string(),
            ));
        }
        if req.revoke {
            affected_grants = state
                .store
                .revoke_rbac_grant(&admin.org_id, target_actor, pid_trimmed, req.role)
                .await?;
        } else {
            let role = req.role.ok_or_else(|| {
                ServerError::BadRequest(
                    "role is required when granting project RBAC access".to_string(),
                )
            })?;
            state
                .store
                .upsert_rbac_grant(RbacGrantRecord {
                    org_id: admin.org_id.clone(),
                    actor_id: target_actor.to_string(),
                    project_id: pid_trimmed.to_string(),
                    role,
                    revoked: false,
                    granted_by: admin.actor_id.clone(),
                    created_at: now.clone(),
                    revoked_at: None,
                })
                .await?;
            affected_grants = 1;
        }
    }

    state.invalidate_auth_cache();

    let action = if req.revoke || req.revoke_token {
        "rbac.revoke"
    } else {
        "rbac.grant"
    };
    let audit = state
        .store
        .append_audit(NewAuditEntry {
            org_id: admin.org_id.to_string(),
            actor_id: admin.actor_id,
            action: action.to_string(),
            resource_type: "rbac".to_string(),
            resource_id: target_actor.to_string(),
            outcome: "allow".to_string(),
            details_json: serde_json::json!({
                "targetActor": target_actor,
                "projectId": req.project_id,
                "role": req.role.map(Role::as_str),
                "revoke": req.revoke,
                "revokeToken": req.revoke_token,
                "affectedGrants": affected_grants,
                "revokedTokens": revoked_tokens,
            })
            .to_string(),
            created_at: now,
        })
        .await?;

    Ok(Json(AdminRbacGrantResponse {
        ok: true,
        org_id: admin.org_id,
        actor_id: target_actor.to_string(),
        affected_grants,
        revoked_tokens,
        audit_seq: audit.seq,
    }))
}

async fn handle_admin_projects(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<AdminProjectRequest>,
) -> ServerResult<Json<AdminProjectResponse>> {
    let admin = state.authenticate(&headers).await?;
    admin.require_org_admin()?;

    state
        .store
        .set_project_enc_tier(
            &admin.org_id,
            &req.project_id,
            req.name.as_deref(),
            req.enc_tier,
        )
        .await?;

    let audit = state
        .store
        .append_audit(NewAuditEntry {
            org_id: admin.org_id.to_string(),
            actor_id: admin.actor_id,
            action: "project.configure".to_string(),
            resource_type: "project".to_string(),
            resource_id: req.project_id.to_string(),
            outcome: "allow".to_string(),
            details_json: serde_json::json!({
                "encTier": req.enc_tier.as_str(),
                "name": req.name,
            })
            .to_string(),
            created_at: now_iso8601_utc(),
        })
        .await?;

    Ok(Json(AdminProjectResponse {
        ok: true,
        org_id: admin.org_id,
        project_id: req.project_id,
        enc_tier: req.enc_tier,
        audit_seq: audit.seq,
    }))
}

async fn handle_admin_kms_rotate(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<KmsRotateRequest>,
) -> ServerResult<Json<KmsRotateResponse>> {
    let admin = state.authenticate(&headers).await?;
    let resp = state.kms.rotate_dek(&admin, req).await?;
    Ok(Json(resp))
}

async fn handle_admin_kms_revoke(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<KmsRevokeRequest>,
) -> ServerResult<Json<KmsRevokeResponse>> {
    let admin = state.authenticate(&headers).await?;
    let resp = state.kms.revoke(&admin, req).await?;
    state.invalidate_auth_cache();
    Ok(Json(resp))
}

async fn handle_kms_unwrap(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<KmsUnwrapRequest>,
) -> ServerResult<Json<KmsUnwrapResponse>> {
    let caller = state.authenticate(&headers).await?;
    let resp = state.kms.unwrap_dek(&caller, req).await?;
    Ok(Json(resp))
}

fn validate_vault_scope_key(
    principal: &Principal,
    raw_scope_key: Option<&str>,
    require_write: bool,
) -> ServerResult<String> {
    let scope_key = raw_scope_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("org:{}", principal.org_id));

    if let Some(target_org) = scope_key.strip_prefix("org:") {
        if target_org.is_empty() || target_org != target_org.trim() {
            return Err(ServerError::BadRequest(format!(
                "INVALID_SCOPE_KEY: vault scopeKey '{scope_key}' must include a non-empty org identifier after 'org:'"
            )));
        }
        let validated_org = OrgId::new(target_org).map_err(|err| {
            ServerError::BadRequest(format!(
                "INVALID_SCOPE_KEY: invalid org identifier in vault scopeKey '{scope_key}': {err}"
            ))
        })?;
        if validated_org != principal.org_id {
            return Err(ServerError::Forbidden(format!(
                "tenant isolation violation: actor '{}' in org '{}' cannot access vault key scope '{}'",
                principal.actor_id, principal.org_id, scope_key
            )));
        }
        Ok(format!("org:{validated_org}"))
    } else if let Some(target_proj) = scope_key.strip_prefix("proj:") {
        if target_proj.is_empty() || target_proj != target_proj.trim() {
            return Err(ServerError::BadRequest(format!(
                "INVALID_SCOPE_KEY: vault scopeKey '{scope_key}' must include a non-empty project identifier after 'proj:'"
            )));
        }
        let validated_proj = ProjectId::new(target_proj).map_err(|err| {
            ServerError::BadRequest(format!(
                "INVALID_SCOPE_KEY: invalid project identifier in vault scopeKey '{scope_key}': {err}"
            ))
        })?;
        if require_write {
            principal.require_project_write(validated_proj.as_str())?;
        } else {
            principal.require_project_read(validated_proj.as_str())?;
        }
        Ok(format!("proj:{validated_proj}"))
    } else {
        Err(ServerError::BadRequest(format!(
            "INVALID_SCOPE_KEY: vault scopeKey '{scope_key}' must start with 'org:<org_id>' or 'proj:<project_id>'"
        )))
    }
}

async fn handle_get_vault_key(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(params): Query<VaultKeyQueryParams>,
) -> ServerResult<Json<VaultKeyGetResponse>> {
    let principal = state.authenticate(&headers).await?;

    if let Some(raw_pid) = params
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let pid = ProjectId::new(raw_pid)?;
        principal.require_project_read(pid.as_str())?;
    } else if !principal.is_org_admin() && principal.readable_projects().is_empty() {
        return Err(ServerError::Forbidden(format!(
            "actor '{}' lacks read permissions in org '{}'",
            principal.actor_id, principal.org_id
        )));
    }

    let scope_key = validate_vault_scope_key(&principal, params.scope_key.as_deref(), false)?;
    let vault_key = state
        .store
        .get_e2ee_vault_key(&principal.org_id, &scope_key)
        .await?;

    Ok(Json(VaultKeyGetResponse {
        org_id: principal.org_id,
        scope_key,
        vault_key,
    }))
}

async fn handle_put_vault_key(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<VaultKeyPutRequest>,
) -> ServerResult<Json<VaultKeyPutResponse>> {
    let principal = state.authenticate(&headers).await?;

    if let Some(ref pid) = req.project_id {
        principal.require_project_write(pid.as_str())?;
    } else if !principal.is_org_admin() && principal.project_write_scope().is_empty() {
        return Err(ServerError::Forbidden(format!(
            "actor '{}' lacks write permission to register E2EE vault key in org '{}'",
            principal.actor_id, principal.org_id
        )));
    }

    let trimmed_scope = req.scope_key.trim();
    if trimmed_scope.is_empty() {
        return Err(ServerError::BadRequest(
            "INVALID_SCOPE_KEY: scopeKey cannot be empty".to_string(),
        ));
    }
    let scope_key = validate_vault_scope_key(&principal, Some(trimmed_scope), true)?;

    // Strictly enforce Zero-Knowledge boundary: only E2EE wrapped key metadata (salt + wrapped DEK)
    // is permitted here — never Enterprise KMS keys and never raw passphrases!
    if req.vault_key.enc_tier == EncTier::EnterpriseKms {
        return Err(ServerError::BadRequest(
            "PUT /v2/vault/key only accepts Zero-Knowledge E2EE wrapped VaultKeyMeta (not enterprise_kms)"
                .to_string(),
        ));
    }
    if req.vault_key.key_id.trim().is_empty()
        || req.vault_key.wrapped_dek_b64.trim().is_empty()
        || req.vault_key.kek_ref.trim().is_empty()
    {
        return Err(ServerError::BadRequest(
            "vaultKey must include non-empty keyId, wrappedDekB64, and kekRef".to_string(),
        ));
    }
    if req.vault_key.enc_tier == EncTier::E2eePassphrase
        && !req.vault_key.kek_ref.starts_with("argon2id:")
    {
        return Err(ServerError::BadRequest(
            "e2ee_passphrase vaultKey kekRef must be an argon2id KDF descriptor".to_string(),
        ));
    }

    let (canonical, created) = state
        .store
        .put_or_get_e2ee_vault_key(&principal.org_id, &scope_key, req.vault_key, &principal.actor_id)
        .await?;

    let _ = state
        .store
        .append_audit(NewAuditEntry {
            org_id: principal.org_id.to_string(),
            actor_id: principal.actor_id,
            action: "vault_key.put".to_string(),
            resource_type: "vault_key".to_string(),
            resource_id: scope_key.clone(),
            outcome: "allow".to_string(),
            details_json: serde_json::json!({
                "scopeKey": scope_key,
                "keyId": canonical.key_id,
                "encTier": canonical.enc_tier.as_str(),
                "created": created,
            })
            .to_string(),
            created_at: now_iso8601_utc(),
        })
        .await?;

    Ok(Json(VaultKeyPutResponse {
        org_id: principal.org_id,
        scope_key,
        vault_key: canonical,
        created,
    }))
}

async fn handle_export_trajectories(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(params): Query<TrajectoryExportParams>,
) -> ServerResult<impl IntoResponse> {
    let principal = state.authenticate(&headers).await?;

    let project_id = match params.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let pid = ProjectId::new(raw)?;
            principal.require_project_read(pid.as_str())?;
            Some(pid)
        }
        None => None,
    };

    let limit = params.limit.unwrap_or(500).clamp(1, 2000);
    let records = state
        .store
        .export_trajectories(TrajectoryExportQuery {
            org_id: principal.org_id.clone(),
            project_scope: principal.readable_projects(),
            project_id: project_id.clone(),
            limit,
        })
        .await?;

    let mut body = String::new();
    for rec in &records {
        body.push_str(&serde_json::to_string(rec)?);
        body.push('\n');
    }

    let _ = state
        .store
        .append_audit(NewAuditEntry {
            org_id: principal.org_id.to_string(),
            actor_id: principal.actor_id,
            action: "export.trajectories".to_string(),
            resource_type: "project".to_string(),
            resource_id: project_id
                .map(|p| p.to_string())
                .unwrap_or_else(|| "*".to_string()),
            outcome: "allow".to_string(),
            details_json: serde_json::json!({ "recordCount": records.len() }).to_string(),
            created_at: now_iso8601_utc(),
        })
        .await?;

    Ok((
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "application/x-ndjson; charset=utf-8",
        )],
        body,
    ))
}

fn now_iso8601_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}
