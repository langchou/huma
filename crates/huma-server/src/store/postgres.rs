//! Enterprise High-Concurrency PostgreSQL [`CatalogStore`] Driver
//! (`crates/huma-server/src/store/postgres.rs`).
//!
//! Uses `tokio-postgres` + `deadpool-postgres` with row-level MVCC transactions keyed by
//! `(org_id, project_id, session_id, head_id)`, row-locked gapless monotonic `server_seq`,
//! per-org advisory-locked SHA-256 audit hash chaining, and GIN `to_tsvector` + `ILIKE` search.

use crate::audit::{compute_audit_entry_hash, AuditLogEntry, NewAuditEntry, AUDIT_GENESIS_HASH};
use crate::auth::{Principal, ProjectScope, RbacGrantRecord, Role, TokenRecord};
use crate::error::{ServerError, ServerResult};
use crate::kms::{KmsKekRecord, KmsKekStatus, CRYPTO_SHREDDED_MARKER};
use crate::presign::ObjectKind;
use crate::sse::SseChangeEvent;
use crate::store::{
    canonical_object_key, event_project_id, CatalogStore, PullQuery, PushCommitInput,
    PushCommitResult, SearchQuery, SearchResponse, ServerSessionSearchHit, ServerTurnSearchHit,
    TrajectoryExportQuery, TrajectoryRecord, TrajectoryTurn,
};
use chrono::{SecondsFormat, Utc};
use deadpool_postgres::{Config as PoolConfig, ManagerConfig, Pool, RecyclingMethod, Runtime};
use huma_core::ids::{ContentHash, HeadId, OrgId, ProjectId, SessionId};
use huma_core::model::{
    EncTier, HwalEvent, HwalEventPayload, KeyScope, TagOp, VaultKeyMeta, VaultKeyStatus,
};
use huma_storage::{PullBatch, PushAck, SyncCursorSet};
use std::collections::{BTreeMap, HashSet};
use std::str::FromStr;
use tokio_postgres::{NoTls, Transaction};
use url::Url;

/// Embedded initial PostgreSQL server catalog DDL.
pub const MIGRATION_0001_SERVER_POSTGRES: &str =
    include_str!("migrations/0001_server_postgres.sql");

/// Production high-concurrency PostgreSQL [`CatalogStore`].
#[derive(Clone)]
pub struct PostgresCatalogStore {
    pool: Pool,
}

impl PostgresCatalogStore {
    /// Connects to a PostgreSQL server using `postgres://` or `postgresql://` URL,
    /// configures a `deadpool-postgres` connection pool, and applies initial DDL migrations.
    pub async fn connect(database_url: &str, max_pool_size: usize) -> ServerResult<Self> {
        let cfg = parse_postgres_url_to_pool_config(database_url, max_pool_size)?;
        let pool = cfg
            .create_pool(Some(Runtime::Tokio1), NoTls)
            .map_err(|e| ServerError::Config(format!("failed creating Postgres pool: {e}")))?;

        let store = Self { pool };
        store.run_migrations().await?;
        Ok(store)
    }

    async fn run_migrations(&self) -> ServerResult<()> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        client
            .batch_execute(MIGRATION_0001_SERVER_POSTGRES)
            .await
            .map_err(|e| ServerError::Database(format!("Postgres migration failed: {e}")))?;
        let now = now_iso8601_utc();
        client
            .execute(
                "INSERT INTO server_schema_migrations(version, applied_at) VALUES (1, $1) ON CONFLICT DO NOTHING",
                &[&now],
            )
            .await
            .map_err(pg_err)?;
        Ok(())
    }
}

/// Parses a `postgres://` / `postgresql://` connection URL into a [`deadpool_postgres::Config`].
pub fn parse_postgres_url_to_pool_config(
    database_url: &str,
    max_pool_size: usize,
) -> ServerResult<PoolConfig> {
    let parsed = Url::parse(database_url).map_err(|e| {
        ServerError::Config(format!("invalid PostgreSQL URL '{database_url}': {e}"))
    })?;
    if !matches!(parsed.scheme(), "postgres" | "postgresql") {
        return Err(ServerError::Config(format!(
            "expected postgres:// or postgresql:// scheme, got '{}'",
            parsed.scheme()
        )));
    }

    let mut cfg = PoolConfig::new();
    cfg.host = parsed.host_str().map(ToString::to_string);
    cfg.port = parsed.port();
    if !parsed.username().is_empty() {
        cfg.user = Some(parsed.username().to_string());
    }
    if let Some(pass) = parsed.password() {
        cfg.password = Some(pass.to_string());
    }
    let db = parsed.path().trim_start_matches('/');
    if !db.is_empty() {
        cfg.dbname = Some(db.to_string());
    }
    cfg.manager = Some(ManagerConfig {
        recycling_method: RecyclingMethod::Fast,
    });
    cfg.pool = Some(deadpool_postgres::PoolConfig::new(max_pool_size.clamp(1, 128)));
    Ok(cfg)
}

fn pg_err(err: tokio_postgres::Error) -> ServerError {
    ServerError::Database(format!("PostgreSQL error: {err}"))
}

fn now_iso8601_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

async fn append_audit_in_pg_tx(
    tx: &Transaction<'_>,
    entry: NewAuditEntry,
) -> ServerResult<AuditLogEntry> {
    // Per-org advisory transaction lock guarantees an unbroken linear SHA-256 audit chain
    // per tenant without cross-tenant contention.
    let lock_key = format!("huma:audit:{}", entry.org_id);
    tx.execute("SELECT pg_advisory_xact_lock(hashtext($1))", &[&lock_key])
        .await
        .map_err(pg_err)?;

    let tip = tx
        .query_opt(
            "SELECT seq, entry_hash FROM server_audit_log WHERE org_id = $1 ORDER BY seq DESC LIMIT 1",
            &[&entry.org_id],
        )
        .await
        .map_err(pg_err)?;

    let (prev_seq, prev_hash) = match tip {
        Some(row) => {
            let s: i64 = row.get(0);
            let h: String = row.get(1);
            (s.max(0) as u64, h)
        }
        None => (0u64, AUDIT_GENESIS_HASH.to_string()),
    };

    let seq = prev_seq.saturating_add(1);
    let entry_hash = compute_audit_entry_hash(
        seq,
        &prev_hash,
        &entry.org_id,
        &entry.actor_id,
        &entry.action,
        &entry.resource_type,
        &entry.resource_id,
        &entry.outcome,
        &entry.details_json,
        &entry.created_at,
    );

    tx.execute(
        "INSERT INTO server_audit_log \
         (org_id, seq, actor_id, action, resource_type, resource_id, outcome, details_json, created_at, prev_hash, entry_hash) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        &[
            &entry.org_id,
            &(seq as i64),
            &entry.actor_id,
            &entry.action,
            &entry.resource_type,
            &entry.resource_id,
            &entry.outcome,
            &entry.details_json,
            &entry.created_at,
            &prev_hash,
            &entry_hash,
        ],
    )
    .await
    .map_err(pg_err)?;

    Ok(AuditLogEntry {
        seq,
        org_id: entry.org_id,
        actor_id: entry.actor_id,
        action: entry.action,
        resource_type: entry.resource_type,
        resource_id: entry.resource_id,
        outcome: entry.outcome,
        details_json: entry.details_json,
        created_at: entry.created_at,
        prev_hash,
        entry_hash,
    })
}

async fn ensure_project_pg_tx(
    tx: &Transaction<'_>,
    org_id: &OrgId,
    project_id: &ProjectId,
    hlc: &str,
    enc_tier: Option<EncTier>,
    now: &str,
) -> ServerResult<EncTier> {
    let tier_insert = enc_tier.unwrap_or(EncTier::EnterpriseKms).as_str();
    // NEVER overwrite an existing server_projects.enc_tier on push (prevents E2EE downgrade
    // & OrgAdmin RBAC bypass). Existing tier changes are restricted to OrgAdmin via POST /v2/admin/projects.
    let row = tx
        .query_one(
            "INSERT INTO server_projects \
             (org_id, project_id, name, name_hlc, project_kind, harnesses_json, enc_tier, created_at, updated_hlc) \
             VALUES ($1, $2, $3, $4, 'git', '[]', $5, $6, $4) \
             ON CONFLICT (org_id, project_id) DO UPDATE SET \
               updated_hlc = CASE WHEN EXCLUDED.updated_hlc > server_projects.updated_hlc \
                                  THEN EXCLUDED.updated_hlc ELSE server_projects.updated_hlc END \
             RETURNING enc_tier",
            &[
                &org_id.as_str(),
                &project_id.as_str(),
                &project_id.as_str(),
                &hlc,
                &tier_insert,
                &now,
            ],
        )
        .await
        .map_err(pg_err)?;
    let raw: String = row.get(0);
    let stored_tier = EncTier::from_str(&raw)?;
    if let Some(requested_tier) = enc_tier {
        if requested_tier != stored_tier {
            return Err(ServerError::Conflict(format!(
                "ENC_TIER_MISMATCH: project '{}' uses '{}' and cannot be pushed with '{}'; OrgAdmin must update via POST /v2/admin/projects",
                project_id, stored_tier, requested_tier
            )));
        }
    }
    Ok(stored_tier)
}

pub(crate) fn escape_ilike(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn parse_vault_key_pg(row: &tokio_postgres::Row) -> ServerResult<VaultKeyMeta> {
    let key_id: String = row.get(0);
    let scope_type: String = row.get(1);
    let scope_id: String = row.get(2);
    let enc_tier: String = row.get(3);
    let wrapped_dek_b64: String = row.get(4);
    let kek_ref: String = row.get(5);
    let status: String = row.get(6);
    let created_at: String = row.get(7);

    let scope = match scope_type.as_str() {
        "vault" => KeyScope::Vault(scope_id),
        "project" => KeyScope::Project(ProjectId::new(scope_id)?),
        "session" => KeyScope::Session(SessionId::from_str(&scope_id)?),
        other => {
            return Err(ServerError::Database(format!(
                "unknown vault_key scope_type '{other}'"
            )))
        }
    };

    Ok(VaultKeyMeta {
        key_id,
        scope,
        enc_tier: EncTier::from_str(&enc_tier)?,
        wrapped_dek_b64,
        kek_ref,
        status: VaultKeyStatus::from_str(&status)?,
        created_at,
    })
}

#[async_trait::async_trait]
impl CatalogStore for PostgresCatalogStore {
    fn driver_name(&self) -> &'static str {
        "postgres"
    }

    async fn health_check(&self) -> ServerResult<()> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let row = client.query_one("SELECT 1", &[]).await.map_err(pg_err)?;
        let v: i32 = row.get(0);
        if v != 1 {
            return Err(ServerError::Database("Postgres health probe failed".into()));
        }
        Ok(())
    }

    async fn upsert_token(&self, rec: TokenRecord) -> ServerResult<()> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let roles_json = serde_json::to_string(&rec.roles)?;
        client
            .execute(
                "INSERT INTO server_tokens (token_hash, actor_id, org_id, roles_json, revoked, created_at, revoked_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7) \
                 ON CONFLICT (token_hash) DO UPDATE SET \
                   actor_id = EXCLUDED.actor_id, \
                   org_id = EXCLUDED.org_id, \
                   roles_json = EXCLUDED.roles_json, \
                   revoked = EXCLUDED.revoked, \
                   revoked_at = EXCLUDED.revoked_at",
                &[
                    &rec.token_hash,
                    &rec.actor_id,
                    &rec.org_id.as_str(),
                    &roles_json,
                    &rec.revoked,
                    &rec.created_at,
                    &rec.revoked_at,
                ],
            )
            .await
            .map_err(pg_err)?;
        Ok(())
    }

    async fn revoke_token_by_actor(&self, org_id: &OrgId, actor_id: &str) -> ServerResult<usize> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let now = now_iso8601_utc();
        let changed = client
            .execute(
                "UPDATE server_tokens SET revoked = TRUE, revoked_at = $1 \
                 WHERE org_id = $2 AND actor_id = $3 AND revoked = FALSE",
                &[&now, &org_id.as_str(), &actor_id],
            )
            .await
            .map_err(pg_err)?;
        Ok(changed as usize)
    }

    async fn upsert_rbac_grant(&self, grant: RbacGrantRecord) -> ServerResult<()> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        client
            .execute(
                "INSERT INTO server_rbac_grants (org_id, actor_id, project_id, role, revoked, granted_by, created_at, revoked_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
                 ON CONFLICT (org_id, actor_id, project_id, role) DO UPDATE SET \
                   revoked = EXCLUDED.revoked, \
                   granted_by = EXCLUDED.granted_by, \
                   revoked_at = EXCLUDED.revoked_at",
                &[
                    &grant.org_id.as_str(),
                    &grant.actor_id,
                    &grant.project_id,
                    &grant.role.as_str(),
                    &grant.revoked,
                    &grant.granted_by,
                    &grant.created_at,
                    &grant.revoked_at,
                ],
            )
            .await
            .map_err(pg_err)?;
        Ok(())
    }

    async fn revoke_rbac_grant(
        &self,
        org_id: &OrgId,
        actor_id: &str,
        project_id: &str,
        role: Option<Role>,
    ) -> ServerResult<usize> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let now = now_iso8601_utc();
        let changed = if let Some(r) = role {
            client
                .execute(
                    "UPDATE server_rbac_grants SET revoked = TRUE, revoked_at = $1 \
                     WHERE org_id = $2 AND actor_id = $3 AND project_id = $4 AND role = $5 AND revoked = FALSE",
                    &[&now, &org_id.as_str(), &actor_id, &project_id, &r.as_str()],
                )
                .await
                .map_err(pg_err)?
        } else {
            client
                .execute(
                    "UPDATE server_rbac_grants SET revoked = TRUE, revoked_at = $1 \
                     WHERE org_id = $2 AND actor_id = $3 AND project_id = $4 AND revoked = FALSE",
                    &[&now, &org_id.as_str(), &actor_id, &project_id],
                )
                .await
                .map_err(pg_err)?
        };
        Ok(changed as usize)
    }

    async fn authenticate_token_hash(&self, token_hash: &str) -> ServerResult<Option<Principal>> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let row = client
            .query_opt(
                "SELECT actor_id, org_id, roles_json, revoked FROM server_tokens WHERE token_hash = $1",
                &[&token_hash],
            )
            .await
            .map_err(pg_err)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let revoked: bool = row.get(3);
        if revoked {
            return Ok(None);
        }

        let actor_id: String = row.get(0);
        let org_id_raw: String = row.get(1);
        let roles_json: String = row.get(2);
        let org_id = OrgId::new(org_id_raw)?;
        let roles: Vec<Role> = serde_json::from_str(&roles_json)?;

        let grant_rows = client
            .query(
                "SELECT project_id, role FROM server_rbac_grants \
                 WHERE org_id = $1 AND actor_id = $2 AND revoked = FALSE",
                &[&org_id.as_str(), &actor_id],
            )
            .await
            .map_err(pg_err)?;
        let mut project_grants: BTreeMap<String, Vec<Role>> = BTreeMap::new();
        for gr in grant_rows {
            let pid: String = gr.get(0);
            let r_str: String = gr.get(1);
            project_grants
                .entry(pid)
                .or_default()
                .push(Role::from_str(&r_str)?);
        }

        Ok(Some(Principal {
            actor_id,
            org_id,
            roles,
            project_grants,
        }))
    }

    async fn set_project_enc_tier(
        &self,
        org_id: &OrgId,
        project_id: &ProjectId,
        name: Option<&str>,
        enc_tier: EncTier,
    ) -> ServerResult<()> {
        let mut client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let now = now_iso8601_utc();
        let proj_name = name.unwrap_or(project_id.as_str());
        tx.execute(
            "INSERT INTO server_projects \
             (org_id, project_id, name, name_hlc, project_kind, harnesses_json, enc_tier, created_at, updated_hlc) \
             VALUES ($1, $2, $3, '', 'git', '[]', $4, $5, '') \
             ON CONFLICT (org_id, project_id) DO UPDATE SET \
               enc_tier = EXCLUDED.enc_tier, \
               name = CASE WHEN $6::TEXT IS NOT NULL THEN EXCLUDED.name ELSE server_projects.name END",
            &[
                &org_id.as_str(),
                &project_id.as_str(),
                &proj_name,
                &enc_tier.as_str(),
                &now,
                &name,
            ],
        )
        .await
        .map_err(pg_err)?;

        if enc_tier != EncTier::EnterpriseKms {
            tx.execute(
                "DELETE FROM server_turns WHERE org_id = $1 AND project_id = $2",
                &[&org_id.as_str(), &project_id.as_str()],
            )
            .await
            .map_err(pg_err)?;
        }
        tx.commit().await.map_err(pg_err)?;
        Ok(())
    }

    async fn get_project_enc_tier(
        &self,
        org_id: &OrgId,
        project_id: &ProjectId,
    ) -> ServerResult<Option<EncTier>> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let row = client
            .query_opt(
                "SELECT enc_tier FROM server_projects WHERE org_id = $1 AND project_id = $2",
                &[&org_id.as_str(), &project_id.as_str()],
            )
            .await
            .map_err(pg_err)?;
        match row {
            Some(r) => {
                let s: String = r.get(0);
                Ok(Some(EncTier::from_str(&s)?))
            }
            None => Ok(None),
        }
    }

    async fn check_objects_present(
        &self,
        org_id: &OrgId,
        project_id: Option<&ProjectId>,
        items: &[(ObjectKind, ContentHash)],
    ) -> ServerResult<HashSet<(ObjectKind, ContentHash)>> {
        if items.is_empty() {
            return Ok(HashSet::new());
        }
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let hashes: Vec<String> = items.iter().map(|(_, h)| h.to_string()).collect();
        let rows = if let Some(pid) = project_id {
            client
                .query(
                    "SELECT kind, hash FROM server_project_objects \
                     WHERE org_id = $1 AND project_id = $2 AND hash = ANY($3)",
                    &[&org_id.as_str(), &pid.as_str(), &hashes],
                )
                .await
                .map_err(pg_err)?
        } else {
            client
                .query(
                    "SELECT kind, hash FROM server_project_objects \
                     WHERE org_id = $1 AND hash = ANY($2)",
                    &[&org_id.as_str(), &hashes],
                )
                .await
                .map_err(pg_err)?
        };

        let mut present = HashSet::new();
        for r in rows {
            let kind_s: String = r.get(0);
            let hash_s: String = r.get(1);
            if let (Ok(k), Ok(h)) = (ObjectKind::from_str(&kind_s), ContentHash::parse(hash_s)) {
                present.insert((k, h));
            }
        }
        Ok(present)
    }

    async fn get_e2ee_vault_key(
        &self,
        org_id: &OrgId,
        scope_key: &str,
    ) -> ServerResult<Option<VaultKeyMeta>> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let row = client
            .query_opt(
                "SELECT vault_key_json FROM server_e2ee_vault_keys \
                 WHERE org_id = $1 AND scope_key = $2",
                &[&org_id.as_str(), &scope_key],
            )
            .await
            .map_err(pg_err)?;
        match row {
            Some(r) => {
                let json: String = r.get(0);
                Ok(Some(serde_json::from_str(&json)?))
            }
            None => Ok(None),
        }
    }

    async fn put_or_get_e2ee_vault_key(
        &self,
        org_id: &OrgId,
        scope_key: &str,
        meta: VaultKeyMeta,
        actor_id: &str,
    ) -> ServerResult<(VaultKeyMeta, bool)> {
        let mut client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let now = now_iso8601_utc();
        let json = serde_json::to_string(&meta)?;

        let inserted = tx
            .execute(
                "INSERT INTO server_e2ee_vault_keys \
                 (org_id, scope_key, vault_key_json, created_by, created_at) \
                 VALUES ($1, $2, $3, $4, $5) \
                 ON CONFLICT (org_id, scope_key) DO NOTHING",
                &[&org_id.as_str(), &scope_key, &json, &actor_id, &now],
            )
            .await
            .map_err(pg_err)?;

        let row = tx
            .query_one(
                "SELECT vault_key_json FROM server_e2ee_vault_keys \
                 WHERE org_id = $1 AND scope_key = $2",
                &[&org_id.as_str(), &scope_key],
            )
            .await
            .map_err(pg_err)?;
        let stored_json: String = row.get(0);
        tx.commit().await.map_err(pg_err)?;

        let canonical: VaultKeyMeta = serde_json::from_str(&stored_json)?;
        Ok((canonical, inserted > 0))
    }

    async fn commit_push(&self, input: PushCommitInput) -> ServerResult<PushCommitResult> {
        if input.events.is_empty() && input.objects.is_empty() && input.searchable_turns.is_empty()
        {
            return Err(ServerError::BadRequest(
                "push batch cannot be completely empty".to_string(),
            ));
        }

        let mut client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let now = now_iso8601_utc();

        // Idempotency check
        if !input.events.is_empty() && input.objects.is_empty() && input.searchable_turns.is_empty()
        {
            let mut all_existing = true;
            let mut max_seq = 0u64;
            for ev in &input.events {
                let row = tx
                    .query_opt(
                        "SELECT server_seq FROM server_events WHERE event_id = $1 AND org_id = $2",
                        &[&ev.event_id.to_string(), &input.org_id.as_str()],
                    )
                    .await
                    .map_err(pg_err)?;
                if let Some(r) = row {
                    let s: i64 = r.get(0);
                    max_seq = max_seq.max(s.max(0) as u64);
                } else {
                    all_existing = false;
                    break;
                }
            }
            if all_existing {
                tx.commit().await.map_err(pg_err)?;
                return Ok(PushCommitResult {
                    ack: PushAck {
                        accepted_event_ids: input.events.iter().map(|e| e.event_id).collect(),
                        cursor_value: max_seq.to_string(),
                        server_seq: Some(max_seq),
                        deduped_objects: 0,
                    },
                    sse_events: Vec::new(),
                    audit_seq: 0,
                });
            }
        }

        // Gapless strictly monotonic server_seq via row-locked UPDATE ... RETURNING
        let seq_row = tx
            .query_one(
                "UPDATE server_sequences SET last_seq = last_seq + 1 \
                 WHERE scope_key = 'sync_seq' RETURNING last_seq",
                &[],
            )
            .await
            .map_err(pg_err)?;
        let server_seq: u64 = seq_row.get::<_, i64>(0).max(0) as u64;

        let mut accepted_event_ids = Vec::with_capacity(input.events.len());
        let mut sse_events = Vec::with_capacity(input.events.len());
        let mut objects_to_register: Vec<(ObjectKind, ContentHash, u64, Option<String>, ProjectId)> =
            Vec::new();
        let mut touched_projects: HashSet<String> = HashSet::new();

        for (ord, ev) in input.events.iter().enumerate() {
            let hlc_str = ev.hlc.encode();
            let ev_project_id = match event_project_id(ev) {
                Some(pid) => {
                    if !input.write_scope.allows(pid.as_str()) {
                        return Err(ServerError::Forbidden(format!(
                            "actor '{}' lacks write permission for project '{}' in org '{}'",
                            input.actor_id, pid, input.org_id
                        )));
                    }
                    if let HwalEventPayload::SessionUpsert { session_id, .. }
                    | HwalEventPayload::HeadAdvance { session_id, .. } = &ev.payload
                    {
                        let sid_str = session_id.to_string();
                        if let Some(row) = tx
                            .query_opt(
                                "SELECT project_id FROM server_sessions \
                                 WHERE org_id = $1 AND session_id = $2 AND project_id != $3 LIMIT 1",
                                &[&input.org_id.as_str(), &sid_str, &pid.as_str()],
                            )
                            .await
                            .map_err(pg_err)?
                        {
                            let existing_pid: String = row.get(0);
                            if !input.write_scope.allows(&existing_pid) || !input.is_org_admin {
                                return Err(ServerError::Forbidden(format!(
                                    "cross-project RBAC violation: session '{}' belongs to project '{}', cannot write under project '{}'",
                                    sid_str, existing_pid, pid
                                )));
                            }
                        }
                    }
                    pid.clone()
                }
                None => {
                    let session_id = match &ev.payload {
                        HwalEventPayload::TagDelta { session_id, .. } => session_id.to_string(),
                        _ => unreachable!(),
                    };
                    let row_sess = tx
                        .query_opt(
                            "SELECT project_id FROM server_sessions WHERE org_id = $1 AND session_id = $2 LIMIT 1",
                            &[&input.org_id.as_str(), &session_id],
                        )
                        .await
                        .map_err(pg_err)?;
                    let found = match row_sess {
                        Some(r) => Some(r.get::<_, String>(0)),
                        None => tx
                            .query_opt(
                                "SELECT project_id FROM server_session_tags WHERE org_id = $1 AND session_id = $2 LIMIT 1",
                                &[&input.org_id.as_str(), &session_id],
                            )
                            .await
                            .map_err(pg_err)?
                            .map(|r| r.get::<_, String>(0)),
                    };
                    let resolved_pid = match found {
                        Some(pid_str) => ProjectId::new(pid_str)?,
                        None => input.default_project_id.clone().ok_or_else(|| {
                            ServerError::BadRequest(format!(
                                "tag_delta for unknown session '{session_id}' requires projectId"
                            ))
                        })?,
                    };
                    if !input.write_scope.allows(resolved_pid.as_str()) {
                        return Err(ServerError::Forbidden(format!(
                            "actor '{}' lacks write permission for session '{}' in project '{}' (org '{}')",
                            input.actor_id, session_id, resolved_pid, input.org_id
                        )));
                    }
                    if !input.is_org_admin {
                        match input.default_project_id.as_ref() {
                            Some(req_pid) if req_pid == &resolved_pid => {}
                            _ => {
                                return Err(ServerError::Forbidden(format!(
                                    "cross-project tag_delta rejected: session '{}' belongs to project '{}', not requested projectId",
                                    session_id, resolved_pid
                                )));
                            }
                        }
                    }
                    resolved_pid
                }
            };

            touched_projects.insert(ev_project_id.to_string());
            let project_tier = ensure_project_pg_tx(
                &tx,
                &input.org_id,
                &ev_project_id,
                &hlc_str,
                input.enc_tier,
                &now,
            )
            .await?;

            let (session_id_opt, head_id_opt) = match &ev.payload {
                HwalEventPayload::ProjectUpsert {
                    project_id,
                    name,
                    project_kind,
                    git_root_commit,
                    git_remote_url,
                    harnesses,
                    created_at,
                    ..
                } => {
                    let harnesses_json = serde_json::to_string(harnesses)?;
                    tx.execute(
                        "INSERT INTO server_projects \
                         (org_id, project_id, name, name_hlc, project_kind, git_root_commit, git_remote_url, harnesses_json, enc_tier, created_at, updated_hlc) \
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $4) \
                         ON CONFLICT (org_id, project_id) DO UPDATE SET \
                           name = CASE WHEN EXCLUDED.name_hlc >= server_projects.name_hlc THEN EXCLUDED.name ELSE server_projects.name END, \
                           name_hlc = CASE WHEN EXCLUDED.name_hlc >= server_projects.name_hlc THEN EXCLUDED.name_hlc ELSE server_projects.name_hlc END, \
                           project_kind = EXCLUDED.project_kind, \
                           git_root_commit = COALESCE(EXCLUDED.git_root_commit, server_projects.git_root_commit), \
                           git_remote_url = COALESCE(EXCLUDED.git_remote_url, server_projects.git_remote_url), \
                           harnesses_json = EXCLUDED.harnesses_json, \
                           updated_hlc = CASE WHEN EXCLUDED.updated_hlc > server_projects.updated_hlc THEN EXCLUDED.updated_hlc ELSE server_projects.updated_hlc END",
                        &[
                            &input.org_id.as_str(),
                            &project_id.as_str(),
                            name,
                            &hlc_str,
                            &project_kind.as_str(),
                            git_root_commit,
                            git_remote_url,
                            &harnesses_json,
                            &project_tier.as_str(),
                            created_at,
                        ],
                    )
                    .await
                    .map_err(pg_err)?;
                    (None, None)
                }
                HwalEventPayload::SessionUpsert {
                    project_id,
                    session_id,
                    display_slug,
                    title,
                    origin_harness,
                    origin_conversation_id,
                    origin_device_id,
                    visibility,
                    archived,
                    created_at,
                } => {
                    let sid_str = session_id.to_string();
                    tx.execute(
                        "INSERT INTO server_sessions \
                         (org_id, project_id, session_id, display_slug, title, title_hlc, origin_harness, origin_conversation_id, origin_device_id, visibility, archived, created_at, updated_hlc) \
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $6) \
                         ON CONFLICT (org_id, project_id, session_id) DO UPDATE SET \
                           display_slug = CASE WHEN EXCLUDED.title_hlc >= server_sessions.title_hlc THEN EXCLUDED.display_slug ELSE server_sessions.display_slug END, \
                           title = CASE WHEN EXCLUDED.title_hlc >= server_sessions.title_hlc THEN EXCLUDED.title ELSE server_sessions.title END, \
                           title_hlc = CASE WHEN EXCLUDED.title_hlc >= server_sessions.title_hlc THEN EXCLUDED.title_hlc ELSE server_sessions.title_hlc END, \
                           visibility = EXCLUDED.visibility, \
                           archived = EXCLUDED.archived, \
                           updated_hlc = CASE WHEN EXCLUDED.updated_hlc > server_sessions.updated_hlc THEN EXCLUDED.updated_hlc ELSE server_sessions.updated_hlc END",
                        &[
                            &input.org_id.as_str(),
                            &project_id.as_str(),
                            &sid_str,
                            display_slug,
                            title,
                            &hlc_str,
                            &origin_harness.as_str(),
                            origin_conversation_id,
                            origin_device_id,
                            &visibility.as_str(),
                            archived,
                            created_at,
                        ],
                    )
                    .await
                    .map_err(pg_err)?;
                    (Some(*session_id), None)
                }
                HwalEventPayload::HeadAdvance {
                    project_id,
                    session_id,
                    head_id,
                    harness,
                    source_conversation_id,
                    snapshot_hash,
                    tip_turn_hash,
                    pack_hash,
                    required_chunks,
                    turn_blob_chunks: _,
                    forked_from,
                } => {
                    let sid_str = session_id.to_string();
                    let chunks_json = serde_json::to_string(required_chunks)?;
                    let forked_json = forked_from
                        .as_ref()
                        .map(serde_json::to_string)
                        .transpose()?;
                    let tip_ref = tip_turn_hash.as_ref().map(ContentHash::as_str);

                    // Row-level MVCC upsert keyed by (org_id, project_id, session_id, head_id)
                    tx.execute(
                        "INSERT INTO server_session_heads \
                         (org_id, project_id, session_id, head_id, owner_device_id, owner_actor_id, harness, source_conversation_id, \
                          head_snapshot_hash, tip_turn_hash, pack_hash, required_chunks_json, forked_from_json, server_seq, updated_hlc, updated_at) \
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16) \
                         ON CONFLICT (org_id, project_id, session_id, head_id) DO UPDATE SET \
                           owner_device_id = EXCLUDED.owner_device_id, \
                           owner_actor_id = EXCLUDED.owner_actor_id, \
                           harness = EXCLUDED.harness, \
                           source_conversation_id = COALESCE(EXCLUDED.source_conversation_id, server_session_heads.source_conversation_id), \
                           head_snapshot_hash = CASE WHEN EXCLUDED.updated_hlc >= server_session_heads.updated_hlc THEN EXCLUDED.head_snapshot_hash ELSE server_session_heads.head_snapshot_hash END, \
                           tip_turn_hash = CASE WHEN EXCLUDED.updated_hlc >= server_session_heads.updated_hlc THEN EXCLUDED.tip_turn_hash ELSE server_session_heads.tip_turn_hash END, \
                           pack_hash = CASE WHEN EXCLUDED.updated_hlc >= server_session_heads.updated_hlc THEN EXCLUDED.pack_hash ELSE server_session_heads.pack_hash END, \
                           required_chunks_json = CASE WHEN EXCLUDED.updated_hlc >= server_session_heads.updated_hlc THEN EXCLUDED.required_chunks_json ELSE server_session_heads.required_chunks_json END, \
                           forked_from_json = COALESCE(EXCLUDED.forked_from_json, server_session_heads.forked_from_json), \
                           server_seq = EXCLUDED.server_seq, \
                           updated_hlc = CASE WHEN EXCLUDED.updated_hlc > server_session_heads.updated_hlc THEN EXCLUDED.updated_hlc ELSE server_session_heads.updated_hlc END, \
                           updated_at = EXCLUDED.updated_at",
                        &[
                            &input.org_id.as_str(),
                            &project_id.as_str(),
                            &sid_str,
                            &head_id.as_str(),
                            &input.writer_device_id,
                            &input.actor_id,
                            &harness.as_str(),
                            source_conversation_id,
                            &snapshot_hash.as_str(),
                            &tip_ref,
                            &pack_hash.as_str(),
                            &chunks_json,
                            &forked_json,
                            &(server_seq as i64),
                            &hlc_str,
                            &now,
                        ],
                    )
                    .await
                    .map_err(pg_err)?;

                    objects_to_register.push((
                        ObjectKind::Pack,
                        pack_hash.clone(),
                        0,
                        None,
                        project_id.clone(),
                    ));
                    for ch in required_chunks {
                        objects_to_register.push((
                            ObjectKind::Chunk,
                            ch.clone(),
                            0,
                            None,
                            project_id.clone(),
                        ));
                    }
                    (Some(*session_id), Some(head_id.clone()))
                }
                HwalEventPayload::TagDelta {
                    session_id,
                    tag,
                    op,
                } => {
                    let sid_str = session_id.to_string();
                    match op {
                        TagOp::Add => {
                            tx.execute(
                                "INSERT INTO server_session_tags (org_id, project_id, session_id, tag, added_hlc, deleted_hlc) \
                                 VALUES ($1, $2, $3, $4, $5, NULL) \
                                 ON CONFLICT (org_id, session_id, tag) DO UPDATE SET \
                                   added_hlc = CASE WHEN EXCLUDED.added_hlc > server_session_tags.added_hlc THEN EXCLUDED.added_hlc ELSE server_session_tags.added_hlc END, \
                                   deleted_hlc = CASE WHEN EXCLUDED.added_hlc >= COALESCE(server_session_tags.deleted_hlc, '') THEN NULL ELSE server_session_tags.deleted_hlc END",
                                &[
                                    &input.org_id.as_str(),
                                    &ev_project_id.as_str(),
                                    &sid_str,
                                    tag,
                                    &hlc_str,
                                ],
                            )
                            .await
                            .map_err(pg_err)?;
                        }
                        TagOp::Remove => {
                            tx.execute(
                                "INSERT INTO server_session_tags (org_id, project_id, session_id, tag, added_hlc, deleted_hlc) \
                                 VALUES ($1, $2, $3, $4, '', $5) \
                                 ON CONFLICT (org_id, session_id, tag) DO UPDATE SET \
                                   deleted_hlc = CASE WHEN EXCLUDED.deleted_hlc > COALESCE(server_session_tags.deleted_hlc, '') THEN EXCLUDED.deleted_hlc ELSE server_session_tags.deleted_hlc END",
                                &[
                                    &input.org_id.as_str(),
                                    &ev_project_id.as_str(),
                                    &sid_str,
                                    tag,
                                    &hlc_str,
                                ],
                            )
                            .await
                            .map_err(pg_err)?;
                        }
                    }
                    (Some(*session_id), None)
                }
            };

            let event_json = serde_json::to_string(ev)?;
            let sid_param = session_id_opt.map(|s| s.to_string());
            let hid_param = head_id_opt.as_ref().map(|h| h.as_str().to_string());
            tx.execute(
                "INSERT INTO server_events \
                 (server_seq, event_ordinal, event_id, org_id, project_id, session_id, head_id, writer_device_id, actor_id, event_type, hlc, event_json, created_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) \
                 ON CONFLICT (event_id) DO NOTHING",
                &[
                    &(server_seq as i64),
                    &(ord as i32),
                    &ev.event_id.to_string(),
                    &input.org_id.as_str(),
                    &ev_project_id.as_str(),
                    &sid_param,
                    &hid_param,
                    &input.writer_device_id,
                    &input.actor_id,
                    &ev.event_type(),
                    &hlc_str,
                    &event_json,
                    &now,
                ],
            )
            .await
            .map_err(pg_err)?;

            accepted_event_ids.push(ev.event_id);
            sse_events.push(SseChangeEvent {
                org_id: input.org_id.clone(),
                project_id: ev_project_id,
                server_seq,
                event_type: ev.event_type().to_string(),
                session_id: session_id_opt,
                head_id: head_id_opt,
                writer_device_id: input.writer_device_id.clone(),
                hlc: ev.hlc,
                created_at: now.clone(),
            });
        }

        if input.events.is_empty() && input.searchable_turns.is_empty() {
            if let Some(ref pid) = input.default_project_id {
                if !input.write_scope.allows(pid.as_str()) {
                    return Err(ServerError::Forbidden(format!(
                        "actor '{}' lacks write permission for project '{}' in org '{}'",
                        input.actor_id, pid, input.org_id
                    )));
                }
                let _ = ensure_project_pg_tx(&tx, &input.org_id, pid, "", input.enc_tier, &now)
                    .await?;
                touched_projects.insert(pid.to_string());
            }
        }

        let fallback_project = input
            .default_project_id
            .clone()
            .or_else(|| {
                touched_projects
                    .iter()
                    .next()
                    .and_then(|s| ProjectId::new(s).ok())
            })
            .unwrap_or_else(ProjectId::global);
        for obj in input.objects {
            objects_to_register.push((
                obj.kind,
                obj.hash,
                obj.size_bytes,
                obj.object_key,
                fallback_project.clone(),
            ));
        }

        let mut deduped_objects = 0usize;
        let mut seen_org = HashSet::new();
        let mut seen_proj = HashSet::new();
        for (kind, hash, size_bytes, opt_key, proj_id) in objects_to_register {
            if seen_proj.insert((proj_id.clone(), kind, hash.clone())) {
                tx.execute(
                    "INSERT INTO server_project_objects \
                     (org_id, project_id, kind, hash, created_at) \
                     VALUES ($1, $2, $3, $4, $5) \
                     ON CONFLICT (org_id, project_id, kind, hash) DO NOTHING",
                    &[
                        &input.org_id.as_str(),
                        &proj_id.as_str(),
                        &kind.as_str(),
                        &hash.as_str(),
                        &now,
                    ],
                )
                .await
                .map_err(pg_err)?;
            }
            if !seen_org.insert((kind, hash.clone())) {
                continue;
            }
            let key = opt_key.unwrap_or_else(|| {
                canonical_object_key(&input.object_key_prefix, &input.org_id, kind, &hash)
            });
            let changed = tx
                .execute(
                    "INSERT INTO server_objects \
                     (org_id, object_kind, object_hash, object_key, size_bytes, first_project_id, uploaded_by_actor, created_at) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
                     ON CONFLICT (org_id, object_kind, object_hash) DO NOTHING",
                    &[
                        &input.org_id.as_str(),
                        &kind.as_str(),
                        &hash.as_str(),
                        &key,
                        &(size_bytes as i64),
                        &proj_id.as_str(),
                        &input.actor_id,
                        &now,
                    ],
                )
                .await
                .map_err(pg_err)?;
            if changed == 0 {
                deduped_objects += 1;
            }
        }

        for turn in input.searchable_turns {
            if !input.write_scope.allows(turn.project_id.as_str()) {
                return Err(ServerError::Forbidden(format!(
                    "actor '{}' lacks write permission for searchable turn in project '{}' (org '{}')",
                    input.actor_id, turn.project_id, input.org_id
                )));
            }
            let tier = ensure_project_pg_tx(
                &tx,
                &input.org_id,
                &turn.project_id,
                &turn.hlc.encode(),
                input.enc_tier,
                &now,
            )
            .await?;
            if tier != EncTier::EnterpriseKms {
                continue;
            }
            let sid_str = turn.session_id.to_string();
            let hlc_enc = turn.hlc.encode();
            tx.execute(
                "INSERT INTO server_turns \
                 (org_id, project_id, session_id, head_id, turn_hash, role, source_harness, content_text, code_commit_sha, code_branch, pr_url, created_at, hlc) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) \
                 ON CONFLICT (org_id, project_id, turn_hash) DO UPDATE SET \
                   code_commit_sha = COALESCE(EXCLUDED.code_commit_sha, server_turns.code_commit_sha), \
                   code_branch = COALESCE(EXCLUDED.code_branch, server_turns.code_branch), \
                   pr_url = COALESCE(EXCLUDED.pr_url, server_turns.pr_url)",
                &[
                    &input.org_id.as_str(),
                    &turn.project_id.as_str(),
                    &sid_str,
                    &turn.head_id.as_str(),
                    &turn.turn_hash.as_str(),
                    &turn.role.as_str(),
                    &turn.source_harness.as_str(),
                    &turn.content_text,
                    &turn.code_commit_sha,
                    &turn.code_branch,
                    &turn.pr_url,
                    &turn.created_at,
                    &hlc_enc,
                ],
            )
            .await
            .map_err(pg_err)?;
        }

        let audit_resource = touched_projects
            .iter()
            .next()
            .cloned()
            .unwrap_or_else(|| fallback_project.to_string());
        let audit = append_audit_in_pg_tx(
            &tx,
            NewAuditEntry {
                org_id: input.org_id.to_string(),
                actor_id: input.actor_id,
                action: "sync.push".to_string(),
                resource_type: "project".to_string(),
                resource_id: audit_resource,
                outcome: "allow".to_string(),
                details_json: serde_json::json!({
                    "serverSeq": server_seq,
                    "eventCount": accepted_event_ids.len(),
                    "dedupedObjects": deduped_objects,
                    "writerDeviceId": input.writer_device_id,
                })
                .to_string(),
                created_at: now,
            },
        )
        .await?;

        tx.commit().await.map_err(pg_err)?;

        Ok(PushCommitResult {
            ack: PushAck {
                accepted_event_ids,
                cursor_value: server_seq.to_string(),
                server_seq: Some(server_seq),
                deduped_objects,
            },
            sse_events,
            audit_seq: audit.seq,
        })
    }

    async fn pull_events(&self, query: PullQuery) -> ServerResult<PullBatch> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let limit = query.limit.clamp(1, 5000);
        let fetch_limit = (limit + 64) as i64;
        let mut updated_cursors = SyncCursorSet::default();

        let allowed_list: Option<Vec<String>> = match &query.project_scope {
            ProjectScope::AllInOrg => None,
            ProjectScope::Specific(list) => {
                if list.is_empty() {
                    return Ok(PullBatch {
                        events: Vec::new(),
                        updated_cursors,
                        has_more: false,
                    });
                }
                Some(list.clone())
            }
        };

        let rows = if let Some(ref pid) = query.project_id {
            if let Some(ref allowed) = allowed_list {
                if !allowed.iter().any(|p| p == pid.as_str()) {
                    return Ok(PullBatch {
                        events: Vec::new(),
                        updated_cursors,
                        has_more: false,
                    });
                }
            }
            client
                .query(
                    "SELECT server_seq, project_id, event_json FROM server_events \
                     WHERE org_id = $1 AND project_id = $2 AND server_seq > $3 \
                     ORDER BY server_seq ASC, event_ordinal ASC LIMIT $4",
                    &[
                        &query.org_id.as_str(),
                        &pid.as_str(),
                        &(query.after_seq as i64),
                        &fetch_limit,
                    ],
                )
                .await
                .map_err(pg_err)?
        } else if let Some(ref allowed) = allowed_list {
            client
                .query(
                    "SELECT server_seq, project_id, event_json FROM server_events \
                     WHERE org_id = $1 AND project_id = ANY($2) AND server_seq > $3 \
                     ORDER BY server_seq ASC, event_ordinal ASC LIMIT $4",
                    &[
                        &query.org_id.as_str(),
                        allowed,
                        &(query.after_seq as i64),
                        &fetch_limit,
                    ],
                )
                .await
                .map_err(pg_err)?
        } else {
            client
                .query(
                    "SELECT server_seq, project_id, event_json FROM server_events \
                     WHERE org_id = $1 AND server_seq > $2 \
                     ORDER BY server_seq ASC, event_ordinal ASC LIMIT $3",
                    &[
                        &query.org_id.as_str(),
                        &(query.after_seq as i64),
                        &fetch_limit,
                    ],
                )
                .await
                .map_err(pg_err)?
        };

        let mut events = Vec::new();
        let mut has_more = false;
        let mut last_seq_emitted: Option<u64> = None;

        for (idx, r) in rows.iter().enumerate() {
            let seq = r.get::<_, i64>(0).max(0) as u64;
            let pid: String = r.get(1);
            let event_json: String = r.get(2);
            if events.len() >= limit && last_seq_emitted != Some(seq) {
                has_more = idx < rows.len();
                break;
            }
            let ev: HwalEvent = serde_json::from_str(&event_json)?;
            events.push(ev);
            last_seq_emitted = Some(seq);
            updated_cursors
                .server_project_cursors
                .insert(pid, seq.to_string());
        }

        if let Some(ref pid) = query.project_id {
            updated_cursors
                .server_project_cursors
                .entry(pid.to_string())
                .or_insert_with(|| query.after_seq.to_string());
        }

        Ok(PullBatch {
            events,
            updated_cursors,
            has_more,
        })
    }

    async fn search(&self, query: SearchQuery) -> ServerResult<SearchResponse> {
        let trimmed = query.query.trim();
        if trimmed.is_empty() {
            return Ok(SearchResponse {
                query: String::new(),
                sessions: Vec::new(),
                turns: Vec::new(),
                used_fts: false,
            });
        }
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let limit = query.limit.clamp(1, 200) as i64;
        let allowed_projects: Option<Vec<String>> = match (&query.project_id, &query.project_scope) {
            (Some(pid), scope) => {
                if !scope.allows(pid.as_str()) {
                    return Ok(SearchResponse {
                        query: trimmed.to_string(),
                        sessions: Vec::new(),
                        turns: Vec::new(),
                        used_fts: false,
                    });
                }
                Some(vec![pid.to_string()])
            }
            (None, ProjectScope::AllInOrg) => None,
            (None, ProjectScope::Specific(list)) => {
                if list.is_empty() {
                    return Ok(SearchResponse {
                        query: trimmed.to_string(),
                        sessions: Vec::new(),
                        turns: Vec::new(),
                        used_fts: false,
                    });
                }
                Some(list.clone())
            }
        };

        let like_pattern = format!("%{}%", escape_ilike(trimmed));

        let s_rows = if let Some(ref allowed) = allowed_projects {
            client
                .query(
                    "SELECT s.project_id, s.session_id, s.title, s.display_slug, s.origin_harness, s.updated_hlc \
                     FROM server_sessions s \
                     JOIN server_projects p ON p.org_id = s.org_id AND p.project_id = s.project_id \
                     WHERE s.org_id = $1 \
                       AND p.enc_tier = 'enterprise_kms' \
                       AND s.project_id = ANY($2) \
                       AND (to_tsvector('simple', coalesce(s.title, '') || ' ' || coalesce(s.display_slug, '')) @@ plainto_tsquery('simple', $3) \
                            OR s.title ILIKE $4 ESCAPE '\\' OR s.display_slug ILIKE $4 ESCAPE '\\') \
                     ORDER BY s.updated_hlc DESC LIMIT $5",
                    &[&query.org_id.as_str(), allowed, &trimmed, &like_pattern, &limit],
                )
                .await
                .map_err(pg_err)?
        } else {
            client
                .query(
                    "SELECT s.project_id, s.session_id, s.title, s.display_slug, s.origin_harness, s.updated_hlc \
                     FROM server_sessions s \
                     JOIN server_projects p ON p.org_id = s.org_id AND p.project_id = s.project_id \
                     WHERE s.org_id = $1 \
                       AND p.enc_tier = 'enterprise_kms' \
                       AND (to_tsvector('simple', coalesce(s.title, '') || ' ' || coalesce(s.display_slug, '')) @@ plainto_tsquery('simple', $2) \
                            OR s.title ILIKE $3 ESCAPE '\\' OR s.display_slug ILIKE $3 ESCAPE '\\') \
                     ORDER BY s.updated_hlc DESC LIMIT $4",
                    &[&query.org_id.as_str(), &trimmed, &like_pattern, &limit],
                )
                .await
                .map_err(pg_err)?
        };

        let mut sessions = Vec::with_capacity(s_rows.len());
        for r in s_rows {
            let pid_str: String = r.get(0);
            let sid_str: String = r.get(1);
            sessions.push(ServerSessionSearchHit {
                project_id: ProjectId::new(pid_str)?,
                session_id: SessionId::from_str(&sid_str)?,
                title: r.get(2),
                display_slug: r.get(3),
                origin_harness: r.get(4),
                updated_hlc: r.get(5),
                score: 1.0,
            });
        }

        let t_rows = if let Some(ref allowed) = allowed_projects {
            client
                .query(
                    "SELECT t.project_id, t.session_id, t.head_id, t.turn_hash, t.role, t.source_harness, t.content_text, \
                            t.code_commit_sha, t.code_branch, t.pr_url, t.created_at \
                     FROM server_turns t \
                     JOIN server_projects p ON p.org_id = t.org_id AND p.project_id = t.project_id \
                     WHERE t.org_id = $1 \
                       AND p.enc_tier = 'enterprise_kms' \
                       AND t.project_id = ANY($2) \
                       AND (to_tsvector('simple', coalesce(t.content_text, '')) @@ plainto_tsquery('simple', $3) \
                            OR t.content_text ILIKE $4 ESCAPE '\\') \
                     ORDER BY t.hlc DESC LIMIT $5",
                    &[&query.org_id.as_str(), allowed, &trimmed, &like_pattern, &limit],
                )
                .await
                .map_err(pg_err)?
        } else {
            client
                .query(
                    "SELECT t.project_id, t.session_id, t.head_id, t.turn_hash, t.role, t.source_harness, t.content_text, \
                            t.code_commit_sha, t.code_branch, t.pr_url, t.created_at \
                     FROM server_turns t \
                     JOIN server_projects p ON p.org_id = t.org_id AND p.project_id = t.project_id \
                     WHERE t.org_id = $1 \
                       AND p.enc_tier = 'enterprise_kms' \
                       AND (to_tsvector('simple', coalesce(t.content_text, '')) @@ plainto_tsquery('simple', $2) \
                            OR t.content_text ILIKE $3 ESCAPE '\\') \
                     ORDER BY t.hlc DESC LIMIT $4",
                    &[&query.org_id.as_str(), &trimmed, &like_pattern, &limit],
                )
                .await
                .map_err(pg_err)?
        };

        let mut turns = Vec::with_capacity(t_rows.len());
        for r in t_rows {
            let pid_str: String = r.get(0);
            let sid_str: String = r.get(1);
            let hid_str: String = r.get(2);
            let th_str: String = r.get(3);
            let full_text: String = r.get(6);
            turns.push(ServerTurnSearchHit {
                project_id: ProjectId::new(pid_str)?,
                session_id: SessionId::from_str(&sid_str)?,
                head_id: HeadId::parse(hid_str)?,
                turn_hash: ContentHash::parse(th_str)?,
                role: r.get(4),
                source_harness: r.get(5),
                content_preview: full_text.chars().take(240).collect(),
                code_commit_sha: r.get(7),
                code_branch: r.get(8),
                pr_url: r.get(9),
                created_at: r.get(10),
                score: 1.0,
            });
        }

        Ok(SearchResponse {
            query: trimmed.to_string(),
            sessions,
            turns,
            used_fts: true,
        })
    }

    async fn ensure_active_kek(
        &self,
        org_id: &OrgId,
        kek_ref: &str,
        kek_material_b64: &str,
    ) -> ServerResult<KmsKekRecord> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let now = now_iso8601_utc();
        client
            .execute(
                "INSERT INTO server_kms_keks (org_id, kek_ref, kek_material_b64, status, created_at, revoked_at) \
                 VALUES ($1, $2, $3, 'active', $4, NULL) ON CONFLICT DO NOTHING",
                &[&org_id.as_str(), &kek_ref, &kek_material_b64, &now],
            )
            .await
            .map_err(pg_err)?;

        let r = client
            .query_one(
                "SELECT org_id, kek_ref, kek_material_b64, status, created_at, revoked_at \
                 FROM server_kms_keks WHERE org_id = $1 AND kek_ref = $2",
                &[&org_id.as_str(), &kek_ref],
            )
            .await
            .map_err(pg_err)?;

        Ok(KmsKekRecord {
            org_id: OrgId::new(r.get::<_, String>(0))?,
            kek_ref: r.get(1),
            kek_material_b64: r.get(2),
            status: KmsKekStatus::from_str(&r.get::<_, String>(3))?,
            created_at: r.get(4),
            revoked_at: r.get(5),
        })
    }

    async fn get_kek(&self, org_id: &OrgId, kek_ref: &str) -> ServerResult<Option<KmsKekRecord>> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let row = client
            .query_opt(
                "SELECT org_id, kek_ref, kek_material_b64, status, created_at, revoked_at \
                 FROM server_kms_keks WHERE org_id = $1 AND kek_ref = $2",
                &[&org_id.as_str(), &kek_ref],
            )
            .await
            .map_err(pg_err)?;
        match row {
            Some(r) => Ok(Some(KmsKekRecord {
                org_id: OrgId::new(r.get::<_, String>(0))?,
                kek_ref: r.get(1),
                kek_material_b64: r.get(2),
                status: KmsKekStatus::from_str(&r.get::<_, String>(3))?,
                created_at: r.get(4),
                revoked_at: r.get(5),
            })),
            None => Ok(None),
        }
    }

    async fn shred_kek(
        &self,
        org_id: &OrgId,
        kek_ref: &str,
        _actor_id: &str,
        _reason: Option<&str>,
    ) -> ServerResult<bool> {
        let mut client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let now = now_iso8601_utc();
        let changed = tx
            .execute(
                "UPDATE server_kms_keks SET status = 'shredded', kek_material_b64 = $1, revoked_at = $2 \
                 WHERE org_id = $3 AND kek_ref = $4",
                &[&CRYPTO_SHREDDED_MARKER, &now, &org_id.as_str(), &kek_ref],
            )
            .await
            .map_err(pg_err)?;
        if changed == 0 {
            tx.commit().await.map_err(pg_err)?;
            return Ok(false);
        }
        tx.execute(
            "UPDATE server_vault_keys SET status = 'revoked', wrapped_dek_b64 = $1, revoked_at = $2 \
             WHERE org_id = $3 AND kek_ref = $4",
            &[&CRYPTO_SHREDDED_MARKER, &now, &org_id.as_str(), &kek_ref],
        )
        .await
        .map_err(pg_err)?;
        tx.commit().await.map_err(pg_err)?;
        Ok(true)
    }

    async fn list_vault_keys_for_scope(
        &self,
        org_id: &OrgId,
        scope_type: &str,
        scope_id: &str,
    ) -> ServerResult<Vec<VaultKeyMeta>> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let rows = client
            .query(
                "SELECT key_id, scope_type, scope_id, enc_tier, wrapped_dek_b64, kek_ref, status, created_at \
                 FROM server_vault_keys \
                 WHERE org_id = $1 AND scope_type = $2 AND scope_id = $3 \
                 ORDER BY created_at ASC, key_id ASC",
                &[&org_id.as_str(), &scope_type, &scope_id],
            )
            .await
            .map_err(pg_err)?;
        rows.iter().map(parse_vault_key_pg).collect()
    }

    async fn get_vault_key(
        &self,
        org_id: &OrgId,
        key_id: &str,
    ) -> ServerResult<Option<VaultKeyMeta>> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let row = client
            .query_opt(
                "SELECT key_id, scope_type, scope_id, enc_tier, wrapped_dek_b64, kek_ref, status, created_at \
                 FROM server_vault_keys WHERE org_id = $1 AND key_id = $2",
                &[&org_id.as_str(), &key_id],
            )
            .await
            .map_err(pg_err)?;
        row.as_ref().map(parse_vault_key_pg).transpose()
    }

    async fn insert_rotated_vault_key(
        &self,
        org_id: &OrgId,
        meta: VaultKeyMeta,
    ) -> ServerResult<Option<String>> {
        let mut client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let scope_type = meta.scope.scope_type();
        let scope_id = meta.scope.scope_id();

        let prev = tx
            .query_opt(
                "SELECT key_id FROM server_vault_keys \
                 WHERE org_id = $1 AND scope_type = $2 AND scope_id = $3 AND status = 'active' LIMIT 1",
                &[&org_id.as_str(), &scope_type, &scope_id],
            )
            .await
            .map_err(pg_err)?
            .map(|r| r.get::<_, String>(0));

        tx.execute(
            "UPDATE server_vault_keys SET status = 'rotated' \
             WHERE org_id = $1 AND scope_type = $2 AND scope_id = $3 AND status = 'active'",
            &[&org_id.as_str(), &scope_type, &scope_id],
        )
        .await
        .map_err(pg_err)?;

        tx.execute(
            "INSERT INTO server_vault_keys \
             (org_id, key_id, scope_type, scope_id, enc_tier, wrapped_dek_b64, kek_ref, status, created_at, revoked_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, NULL)",
            &[
                &org_id.as_str(),
                &meta.key_id,
                &scope_type,
                &scope_id,
                &meta.enc_tier.as_str(),
                &meta.wrapped_dek_b64,
                &meta.kek_ref,
                &meta.status.as_str(),
                &meta.created_at,
            ],
        )
        .await
        .map_err(pg_err)?;

        tx.commit().await.map_err(pg_err)?;
        Ok(prev)
    }

    async fn revoke_vault_key(&self, org_id: &OrgId, key_id: &str) -> ServerResult<bool> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let now = now_iso8601_utc();
        let changed = client
            .execute(
                "UPDATE server_vault_keys SET status = 'revoked', wrapped_dek_b64 = $1, revoked_at = $2 \
                 WHERE org_id = $3 AND key_id = $4",
                &[&CRYPTO_SHREDDED_MARKER, &now, &org_id.as_str(), &key_id],
            )
            .await
            .map_err(pg_err)?;
        Ok(changed > 0)
    }

    async fn revoke_kms_principal(
        &self,
        org_id: &OrgId,
        actor_id: &str,
        kek_ref: &str,
        revoked_by: &str,
        reason: Option<&str>,
    ) -> ServerResult<()> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let now = now_iso8601_utc();
        client
            .execute(
                "INSERT INTO server_kms_principal_revocations (org_id, actor_id, kek_ref, revoked_by, reason, revoked_at) \
                 VALUES ($1, $2, $3, $4, $5, $6) \
                 ON CONFLICT (org_id, actor_id, kek_ref) DO UPDATE SET \
                   revoked_by = EXCLUDED.revoked_by, \
                   reason = EXCLUDED.reason, \
                   revoked_at = EXCLUDED.revoked_at",
                &[
                    &org_id.as_str(),
                    &actor_id,
                    &kek_ref,
                    &revoked_by,
                    &reason,
                    &now,
                ],
            )
            .await
            .map_err(pg_err)?;
        Ok(())
    }

    async fn is_kms_principal_revoked(
        &self,
        org_id: &OrgId,
        actor_id: &str,
        kek_ref: &str,
    ) -> ServerResult<bool> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let row = client
            .query_opt(
                "SELECT 1 FROM server_kms_principal_revocations \
                 WHERE org_id = $1 AND actor_id = $2 AND (kek_ref = '*' OR kek_ref = $3) LIMIT 1",
                &[&org_id.as_str(), &actor_id, &kek_ref],
            )
            .await
            .map_err(pg_err)?;
        Ok(row.is_some())
    }

    async fn append_audit(&self, entry: NewAuditEntry) -> ServerResult<AuditLogEntry> {
        let mut client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let out = append_audit_in_pg_tx(&tx, entry).await?;
        tx.commit().await.map_err(pg_err)?;
        Ok(out)
    }

    async fn list_audit(
        &self,
        org_id: &OrgId,
        after_seq: u64,
        limit: usize,
    ) -> ServerResult<Vec<AuditLogEntry>> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let lim = limit.clamp(1, 5000) as i64;
        let rows = client
            .query(
                "SELECT seq, org_id, actor_id, action, resource_type, resource_id, outcome, details_json, created_at, prev_hash, entry_hash \
                 FROM server_audit_log \
                 WHERE org_id = $1 AND seq > $2 \
                 ORDER BY seq ASC LIMIT $3",
                &[&org_id.as_str(), &(after_seq as i64), &lim],
            )
            .await
            .map_err(pg_err)?;
        Ok(rows
            .into_iter()
            .map(|r| AuditLogEntry {
                seq: r.get::<_, i64>(0).max(0) as u64,
                org_id: r.get(1),
                actor_id: r.get(2),
                action: r.get(3),
                resource_type: r.get(4),
                resource_id: r.get(5),
                outcome: r.get(6),
                details_json: r.get(7),
                created_at: r.get(8),
                prev_hash: r.get(9),
                entry_hash: r.get(10),
            })
            .collect())
    }

    async fn export_trajectories(
        &self,
        query: TrajectoryExportQuery,
    ) -> ServerResult<Vec<TrajectoryRecord>> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| ServerError::Database(format!("Postgres pool get failed: {e}")))?;
        let limit = query.limit.clamp(1, 2000) as i64;
        let allowed_projects: Option<Vec<String>> = match (&query.project_id, &query.project_scope) {
            (Some(pid), scope) => {
                if !scope.allows(pid.as_str()) {
                    return Ok(Vec::new());
                }
                Some(vec![pid.to_string()])
            }
            (None, ProjectScope::AllInOrg) => None,
            (None, ProjectScope::Specific(list)) => {
                if list.is_empty() {
                    return Ok(Vec::new());
                }
                Some(list.clone())
            }
        };

        let rows = if let Some(ref allowed) = allowed_projects {
            client
                .query(
                    "SELECT h.project_id, h.session_id, h.head_id, COALESCE(s.title, h.session_id), h.harness, \
                            h.owner_device_id, h.head_snapshot_hash, h.tip_turn_hash, h.pack_hash, h.server_seq, h.updated_at, \
                            p.enc_tier \
                     FROM server_session_heads h \
                     JOIN server_projects p ON p.org_id = h.org_id AND p.project_id = h.project_id \
                     LEFT JOIN server_sessions s ON s.org_id = h.org_id AND s.project_id = h.project_id AND s.session_id = h.session_id \
                     WHERE h.org_id = $1 \
                       AND h.project_id = ANY($2) \
                     ORDER BY h.server_seq ASC LIMIT $3",
                    &[&query.org_id.as_str(), allowed, &limit],
                )
                .await
                .map_err(pg_err)?
        } else {
            client
                .query(
                    "SELECT h.project_id, h.session_id, h.head_id, COALESCE(s.title, h.session_id), h.harness, \
                            h.owner_device_id, h.head_snapshot_hash, h.tip_turn_hash, h.pack_hash, h.server_seq, h.updated_at, \
                            p.enc_tier \
                     FROM server_session_heads h \
                     JOIN server_projects p ON p.org_id = h.org_id AND p.project_id = h.project_id \
                     LEFT JOIN server_sessions s ON s.org_id = h.org_id AND s.project_id = h.project_id AND s.session_id = h.session_id \
                     WHERE h.org_id = $1 \
                     ORDER BY h.server_seq ASC LIMIT $2",
                    &[&query.org_id.as_str(), &limit],
                )
                .await
                .map_err(pg_err)?
        };

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let pid_str: String = r.get(0);
            let sid_str: String = r.get(1);
            let hid_str: String = r.get(2);
            let enc_tier_str: String = r.get(11);

            let mut turns = Vec::new();
            let mut latest_commit = None;
            let mut latest_branch = None;
            let mut latest_pr = None;

            if enc_tier_str == EncTier::EnterpriseKms.as_str() {
                let t_rows = client
                    .query(
                        "SELECT turn_hash, role, source_harness, content_text, code_commit_sha, code_branch, pr_url, created_at, hlc \
                         FROM server_turns \
                         WHERE org_id = $1 AND project_id = $2 AND session_id = $3 AND head_id = $4 \
                         ORDER BY hlc ASC",
                        &[&query.org_id.as_str(), &pid_str, &sid_str, &hid_str],
                    )
                    .await
                    .map_err(pg_err)?;
                for tr in t_rows {
                    let th_str: String = tr.get(0);
                    let c_sha: Option<String> = tr.get(4);
                    let c_branch: Option<String> = tr.get(5);
                    let pr_u: Option<String> = tr.get(6);
                    if c_sha.is_some() {
                        latest_commit = c_sha.clone();
                    }
                    if c_branch.is_some() {
                        latest_branch = c_branch.clone();
                    }
                    if pr_u.is_some() {
                        latest_pr = pr_u.clone();
                    }
                    turns.push(TrajectoryTurn {
                        turn_hash: ContentHash::parse(th_str)?,
                        role: tr.get(1),
                        source_harness: tr.get(2),
                        content_text: tr.get(3),
                        code_commit_sha: c_sha,
                        code_branch: c_branch,
                        pr_url: pr_u,
                        created_at: tr.get(7),
                        hlc: tr.get(8),
                    });
                }
            }

            out.push(TrajectoryRecord {
                org_id: query.org_id.clone(),
                project_id: ProjectId::new(pid_str)?,
                session_id: SessionId::from_str(&sid_str)?,
                head_id: HeadId::parse(hid_str)?,
                title: r.get(3),
                harness: r.get(4),
                owner_device_id: r.get(5),
                snapshot_hash: r.get(6),
                tip_turn_hash: r.get(7),
                pack_hash: r.get(8),
                code_commit_sha: latest_commit,
                code_branch: latest_branch,
                pr_url: latest_pr,
                server_seq: r.get::<_, i64>(9).max(0) as u64,
                updated_at: r.get(10),
                turns,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::verify_audit_chain;
    use huma_core::hash::sha256_bytes;
    use huma_core::hlc::Hlc;
    use huma_core::ids::HarnessId;
    use uuid::Uuid;

    #[test]
    fn postgres_ddl_defines_all_mvcc_tables_and_gin_indexes() {
        let ddl = MIGRATION_0001_SERVER_POSTGRES;
        for required in [
            "CREATE TABLE IF NOT EXISTS server_schema_migrations",
            "CREATE TABLE IF NOT EXISTS server_sequences",
            "CREATE TABLE IF NOT EXISTS server_tokens",
            "CREATE TABLE IF NOT EXISTS server_rbac_grants",
            "CREATE TABLE IF NOT EXISTS server_projects",
            "CREATE TABLE IF NOT EXISTS server_sessions",
            "CREATE TABLE IF NOT EXISTS server_session_heads",
            "PRIMARY KEY (org_id, project_id, session_id, head_id)",
            "CREATE TABLE IF NOT EXISTS server_events",
            "CREATE TABLE IF NOT EXISTS server_objects",
            "CREATE TABLE IF NOT EXISTS server_project_objects",
            "CREATE TABLE IF NOT EXISTS server_turns",
            "CREATE TABLE IF NOT EXISTS server_kms_keks",
            "CREATE TABLE IF NOT EXISTS server_vault_keys",
            "CREATE TABLE IF NOT EXISTS server_e2ee_vault_keys",
            "CREATE TABLE IF NOT EXISTS server_kms_principal_revocations",
            "CREATE TABLE IF NOT EXISTS server_audit_log",
            "USING GIN (to_tsvector('simple'",
        ] {
            assert!(
                ddl.contains(required),
                "Postgres DDL missing required clause: {required}"
            );
        }
    }

    #[test]
    fn escapes_postgres_ilike_wildcards_and_backslashes() {
        assert_eq!(escape_ilike("plain-query"), "plain-query");
        assert_eq!(escape_ilike("100%_match"), "100\\%\\_match");
        assert_eq!(escape_ilike(r"a\b%c_d"), r"a\\b\%c\_d");
        assert_eq!(escape_ilike("%%%___\\\\"), r"\%\%\%\_\_\_\\\\");
        assert_eq!(format!("%{}%", escape_ilike("50%_off\\x")), r"%50\%\_off\\x%");
    }

    #[test]
    fn parses_postgres_url_into_deadpool_config() {
        let cfg = parse_postgres_url_to_pool_config(
            "postgres://huma_user:secret@db.internal:5433/huma_catalog",
            24,
        )
        .unwrap();
        assert_eq!(cfg.host.as_deref(), Some("db.internal"));
        assert_eq!(cfg.port, Some(5433));
        assert_eq!(cfg.user.as_deref(), Some("huma_user"));
        assert_eq!(cfg.password.as_deref(), Some("secret"));
        assert_eq!(cfg.dbname.as_deref(), Some("huma_catalog"));
        assert_eq!(cfg.pool.unwrap().max_size, 24);

        assert!(parse_postgres_url_to_pool_config("sqlite://local.db", 4).is_err());
    }

    /// Live PostgreSQL integration test — cleanly gated on `HUMA_TEST_POSTGRES_URL`.
    #[tokio::test]
    async fn live_postgres_push_pull_audit_round_trip() {
        let Ok(url) = std::env::var("HUMA_TEST_POSTGRES_URL") else {
            return;
        };
        if url.trim().is_empty() {
            return;
        }

        let store = PostgresCatalogStore::connect(&url, 8).await.unwrap();
        store.health_check().await.unwrap();

        let org = OrgId::new(format!("pg-test-{}", Uuid::now_v7())).unwrap();
        let proj = ProjectId::new("git-1234567890abcdef").unwrap();
        let sess = SessionId::new_random_v7();
        let head = HeadId::new("pg-runner", HarnessId::ClaudeCode, "main");
        let node = Hlc::node_id_from_device("pg-runner");
        let hlc = Hlc::new(1_765_000_000_000, 0, node).unwrap();

        let res = store
            .commit_push(PushCommitInput {
                org_id: org.clone(),
                actor_id: "pg-actor".to_string(),
                writer_device_id: "pg-runner".to_string(),
                default_project_id: Some(proj.clone()),
                write_scope: ProjectScope::AllInOrg,
                is_org_admin: true,
                events: vec![HwalEvent {
                    event_id: Uuid::now_v7(),
                    hlc,
                    payload: HwalEventPayload::HeadAdvance {
                        project_id: proj.clone(),
                        session_id: sess,
                        head_id: head,
                        harness: HarnessId::ClaudeCode,
                        source_conversation_id: Some("conv-pg".to_string()),
                        snapshot_hash: ContentHash::from_bytes(sha256_bytes(b"pg-snap")),
                        tip_turn_hash: Some(ContentHash::from_bytes(sha256_bytes(b"pg-turn"))),
                        pack_hash: ContentHash::from_bytes(sha256_bytes(b"pg-pack")),
                        required_chunks: vec![ContentHash::from_bytes(sha256_bytes(b"pg-chk"))],
                        turn_blob_chunks: Vec::new(),
                        forked_from: None,
                    },
                }],
                objects: Vec::new(),
                enc_tier: Some(EncTier::EnterpriseKms),
                searchable_turns: Vec::new(),
                object_key_prefix: String::new(),
            })
            .await
            .unwrap();

        assert!(res.ack.server_seq.unwrap() >= 1);

        let pulled = store
            .pull_events(PullQuery {
                org_id: org.clone(),
                project_scope: ProjectScope::AllInOrg,
                project_id: Some(proj),
                after_seq: 0,
                limit: 100,
            })
            .await
            .unwrap();
        assert_eq!(pulled.events.len(), 1);

        let audit = store.list_audit(&org, 0, 100).await.unwrap();
        let check = verify_audit_chain(&audit);
        assert!(check.valid, "Postgres audit chain invalid: {check:?}");
    }
}
