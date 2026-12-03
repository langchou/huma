//! Huma v2 Enterprise Self-Hosted Sync Catalog Server (Mode B, Phase 4).
//!
//! Pure-Rust single-binary server + embeddable library crate implementing:
//! - Dual catalog database drivers: [`SqliteCatalogStore`] (single-binary WAL + FTS5 trigram +
//!   micro-batch group commit) and [`PostgresCatalogStore`] (high-concurrency row-level MVCC).
//! - Pure-Rust AWS SigV4 query-string presigner ([`PresignSigner`]) for direct Desktop ↔ S3/R2/MinIO/OSS
//!   transfers with org-scoped instant hash deduplication.
//! - Multi-tenant RBAC authentication ([`Principal`], [`Role`]) enforced across every endpoint.
//! - Enterprise KMS DEK rotation, immediate offboarding revocation, crypto-shredding, and
//!   Zero-Knowledge E2EE privacy boundaries ([`ServerKmsService`]).
//! - Real-time RBAC-filtered SSE change streams ([`SseHub`]).
//! - Verifiable per-org SHA-256 hash-chained audit logs ([`verify_audit_chain`]).
//! - Enterprise JSONL trajectory export linking PR↔Session provenance.

pub mod api;
pub mod audit;
pub mod auth;
pub mod config;
pub mod error;
pub mod kms;
pub mod presign;
pub mod sse;
pub mod store;

pub use api::{
    build_router, AdminProjectRequest, AdminProjectResponse, AdminRbacGrantRequest,
    AdminRbacGrantResponse, AuditLogResponse, ServerState, VaultKeyGetResponse, VaultKeyPutRequest,
    VaultKeyPutResponse,
};
pub use audit::{
    compute_audit_entry_hash, verify_audit_chain, AuditChainVerification, AuditLogEntry,
    NewAuditEntry, AUDIT_GENESIS_HASH,
};
pub use auth::{
    extract_bearer_token, hash_bearer_token, Principal, ProjectScope, RbacGrantRecord, Role,
    TokenRecord, ALL_PROJECTS_WILDCARD,
};
pub use config::{DatabaseConfig, ServerConfig};
pub use error::{ServerError, ServerResult};
pub use kms::{
    KmsKekRecord, KmsKekStatus, KmsRevokeRequest, KmsRevokeResponse, KmsRotateRequest,
    KmsRotateResponse, KmsUnwrapRequest, KmsUnwrapResponse, ServerKmsService,
    CRYPTO_SHREDDED_MARKER,
};
pub use presign::{
    aws_uri_encode, ObjectKind, PresignDirection, PresignObjectItem, PresignRequest,
    PresignResponse, PresignSigner, PresignedObjectResult, S3PresignConfig,
    DEFAULT_PRESIGN_TTL_SECS, MAX_PRESIGN_TTL_SECS,
};
pub use sse::{SseChangeEvent, SseHub};
pub use store::{
    CatalogStore, PostgresCatalogStore, PullQuery, PushCommitInput, PushCommitResult, PushRequest,
    RegisteredObjectInput, SearchQuery, SearchResponse, SearchableTurnInput,
    ServerSessionSearchHit, ServerTurnSearchHit, SqliteCatalogStore, TrajectoryExportQuery,
    TrajectoryRecord, TrajectoryTurn, MIGRATION_0001_SERVER_POSTGRES, MIGRATION_0001_SERVER_SQLITE,
};

use std::sync::Arc;

/// Wire protocol version spoken by `huma-server` HTTP/SSE endpoints (`/v2/...`).
pub const SERVER_PROTOCOL_VERSION: u32 = 2;

/// Initializes the configured [`CatalogStore`], [`PresignSigner`], and [`ServerState`],
/// seeding `HUMA_SERVER_ADMIN_TOKEN` (if provided) as an `OrgAdmin` on `default_org_id`.
pub async fn build_server_state(config: &ServerConfig) -> ServerResult<ServerState> {
    let store: Arc<dyn CatalogStore> = match &config.database {
        DatabaseConfig::Sqlite {
            path,
            reader_pool_size,
            max_write_batch,
        } => match path {
            Some(p) => Arc::new(SqliteCatalogStore::open(
                p,
                *reader_pool_size,
                *max_write_batch,
            )?),
            None => Arc::new(SqliteCatalogStore::open_in_memory()?),
        },
        DatabaseConfig::Postgres { url, max_pool_size } => {
            Arc::new(PostgresCatalogStore::connect(url, *max_pool_size).await?)
        }
    };

    let presigner = PresignSigner::new(config.s3.clone())?;
    let state = ServerState::new(
        store,
        presigner,
        config.s3.prefix.clone(),
        config.sse_capacity,
    );

    if let Some(ref admin_token) = config.admin_token {
        state
            .seed_principal(
                admin_token,
                "bootstrap-admin",
                config.default_org_id.clone(),
                vec![Role::OrgAdmin],
                vec![(ALL_PROJECTS_WILDCARD.to_string(), Role::OrgAdmin)],
            )
            .await?;
    }

    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_protocol_version_is_v2() {
        assert_eq!(SERVER_PROTOCOL_VERSION, 2);
    }
}
