//! Pluggable Enterprise KMS key registry, DEK rotation, offboarding revocation,
//! and crypto-shredding (`ARCHITECTURE_V2.md` §6, ADR-10).
//!
//! Enforces the strict dual-tier `HUMAENC2` boundary:
//! - [`EncTier::EnterpriseKms`]: KEK managed by enterprise KMS; DEKs are wrapped with AES-256-GCM
//!   authenticated against `(key_id, scope)` AAD; supports version rotation (`v1 -> v2`),
//!   instant offboarding principal revocation, and irreversible KEK/DEK crypto-shredding.
//! - [`EncTier::E2eePassphrase`] / [`EncTier::E2eeX25519`]: Zero-knowledge boundary; the server
//!   never holds keys, refuses server-side DEK unwrap/rotate, and never indexes content in search.

use crate::audit::NewAuditEntry;
use crate::auth::Principal;
use crate::error::{ServerError, ServerResult};
use crate::store::CatalogStore;
use aes_gcm::{
    aead::{AeadInPlace, KeyInit},
    Aes256Gcm, Nonce, Tag,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chrono::{SecondsFormat, Utc};
use huma_core::crypto::providers::{format_scope_prefix, format_versioned_key_id};
use huma_core::ids::{OrgId, ProjectId};
use huma_core::model::{EncTier, KeyScope, VaultKeyMeta, VaultKeyStatus};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use zeroize::Zeroizing;

const WRAP_VERSION: u8 = 0x01;
const WRAP_NONCE_LEN: usize = 12;
const WRAP_TAG_LEN: usize = 16;
const DEK_LEN: usize = 32;

/// Placeholder stored after a KEK or DEK is crypto-shredded (all key bytes irrevocably erased).
pub const CRYPTO_SHREDDED_MARKER: &str = "SHREDDED";

/// Lifecycle status of an Enterprise KMS Key Encryption Key (KEK).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KmsKekStatus {
    Active,
    Revoked,
    Shredded,
}

impl KmsKekStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Revoked => "revoked",
            Self::Shredded => "shredded",
        }
    }
}

impl fmt::Display for KmsKekStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for KmsKekStatus {
    type Err = ServerError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "active" => Ok(Self::Active),
            "revoked" => Ok(Self::Revoked),
            "shredded" => Ok(Self::Shredded),
            other => Err(ServerError::Database(format!(
                "unknown KMS KEK status: '{other}'"
            ))),
        }
    }
}

/// Persisted KEK metadata and (for built-in self-hosted KMS) raw KEK key material.
#[derive(Clone)]
pub struct KmsKekRecord {
    pub org_id: OrgId,
    pub kek_ref: String,
    pub kek_material_b64: String,
    pub status: KmsKekStatus,
    pub created_at: String,
    pub revoked_at: Option<String>,
}

impl fmt::Debug for KmsKekRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KmsKekRecord")
            .field("org_id", &self.org_id)
            .field("kek_ref", &self.kek_ref)
            .field("kek_material_b64", &"<redacted>")
            .field("status", &self.status)
            .field("created_at", &self.created_at)
            .field("revoked_at", &self.revoked_at)
            .finish()
    }
}

/// Request body for `POST /v2/admin/kms/rotate`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KmsRotateRequest {
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub scope: Option<KeyScope>,
    #[serde(default)]
    pub kek_ref: Option<String>,
}

/// Response body for `POST /v2/admin/kms/rotate`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KmsRotateResponse {
    pub key_meta: VaultKeyMeta,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_key_id: Option<String>,
    pub version: u32,
    pub audit_seq: u64,
}

/// Request body for `POST /v2/admin/kms/revoke`.
///
/// Supports immediate offboarding principal revocation (`actorId`), individual DEK revocation
/// (`keyId`), and/or irreversible KEK crypto-shredding (`kekRef`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KmsRevokeRequest {
    #[serde(default)]
    pub actor_id: Option<String>,
    #[serde(default)]
    pub key_id: Option<String>,
    #[serde(default)]
    pub kek_ref: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Response body for `POST /v2/admin/kms/revoke`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KmsRevokeResponse {
    pub revoked_actor_id: Option<String>,
    pub revoked_key_id: Option<String>,
    pub shredded_kek_ref: Option<String>,
    pub audit_seq: u64,
}

/// Request body for `POST /v2/kms/unwrap`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KmsUnwrapRequest {
    #[serde(default)]
    pub key_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
}

/// Response body for `POST /v2/kms/unwrap`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KmsUnwrapResponse {
    pub key_id: String,
    pub enc_tier: EncTier,
    pub dek_b64: String,
    pub kek_ref: String,
    pub status: VaultKeyStatus,
}

/// Enterprise KMS service backed by [`CatalogStore`].
#[derive(Clone)]
pub struct ServerKmsService {
    store: Arc<dyn CatalogStore>,
}

impl ServerKmsService {
    pub fn new(store: Arc<dyn CatalogStore>) -> Self {
        Self { store }
    }

    /// Default per-org KEK reference identifier (`kms://huma/<orgId>/primary`).
    pub fn default_kek_ref(org_id: &OrgId) -> String {
        format!("kms://huma/{}/primary", org_id.as_str())
    }

    /// Ensures an active 256-bit KEK exists for `(org_id, kek_ref)` and returns it.
    /// Fails with [`ServerError::KmsDenied`] if the KEK exists but has been revoked or shredded.
    async fn ensure_or_load_active_kek(
        &self,
        org_id: &OrgId,
        kek_ref: &str,
    ) -> ServerResult<(KmsKekRecord, Zeroizing<[u8; 32]>)> {
        let mut raw_kek = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(&mut *raw_kek);
        let candidate_b64 = BASE64_STANDARD.encode(*raw_kek);

        let rec = self
            .store
            .ensure_active_kek(org_id, kek_ref, &candidate_b64)
            .await?;

        if rec.status != KmsKekStatus::Active {
            return Err(ServerError::KmsDenied(format!(
                "KMS KEK '{}' is {} and cannot wrap or unwrap keys",
                rec.kek_ref, rec.status
            )));
        }

        let decoded = decode_kek_material(&rec)?;
        Ok((rec, decoded))
    }

    /// Rotates (or initializes v1 of) an Enterprise KMS DEK for `scope` (`v1 -> v2 -> ...`).
    pub async fn rotate_dek(
        &self,
        admin: &Principal,
        req: KmsRotateRequest,
    ) -> ServerResult<KmsRotateResponse> {
        admin.require_org_admin()?;

        let scope = resolve_scope(req.project_id, req.scope)?;

        // Enforce zero-knowledge boundary: refuse server-managed KMS DEKs on E2EE projects!
        if let KeyScope::Project(ref pid) = scope {
            if let Some(tier) = self.store.get_project_enc_tier(&admin.org_id, pid).await? {
                if tier != EncTier::EnterpriseKms {
                    return Err(ServerError::Forbidden(format!(
                        "zero-knowledge boundary: project '{}' uses '{}' and cannot use Enterprise KMS DEKs",
                        pid, tier
                    )));
                }
            }
        }

        let kek_ref = req
            .kek_ref
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| Self::default_kek_ref(&admin.org_id));

        let (_kek_rec, kek_bytes) = self
            .ensure_or_load_active_kek(&admin.org_id, &kek_ref)
            .await?;

        let existing = self
            .store
            .list_vault_keys_for_scope(&admin.org_id, scope.scope_type(), &scope.scope_id())
            .await?;
        let next_version = existing
            .iter()
            .filter_map(|k| parse_key_version(&k.key_id))
            .max()
            .unwrap_or(0)
            .saturating_add(1);

        let key_id = format_versioned_key_id(&scope, next_version);
        let mut dek = Zeroizing::new([0u8; DEK_LEN]);
        OsRng.fill_bytes(&mut *dek);

        let aad = kms_wrap_aad(&key_id, &scope);
        let wrapped = aes_gcm_wrap_dek(&kek_bytes, &dek, &aad)?;

        let meta = VaultKeyMeta {
            key_id: key_id.clone(),
            scope: scope.clone(),
            enc_tier: EncTier::EnterpriseKms,
            wrapped_dek_b64: BASE64_STANDARD.encode(wrapped),
            kek_ref: kek_ref.clone(),
            status: VaultKeyStatus::Active,
            created_at: now_iso8601_utc(),
        };

        let previous_key_id = self
            .store
            .insert_rotated_vault_key(&admin.org_id, meta.clone())
            .await?;

        let details = serde_json::json!({
            "keyId": key_id,
            "previousKeyId": previous_key_id,
            "version": next_version,
            "scopeType": scope.scope_type(),
            "scopeId": scope.scope_id(),
            "kekRef": kek_ref,
        });
        let audit = self
            .store
            .append_audit(NewAuditEntry {
                org_id: admin.org_id.to_string(),
                actor_id: admin.actor_id.clone(),
                action: "kms.rotate".to_string(),
                resource_type: "vault_key".to_string(),
                resource_id: meta.key_id.clone(),
                outcome: "allow".to_string(),
                details_json: details.to_string(),
                created_at: now_iso8601_utc(),
            })
            .await?;

        Ok(KmsRotateResponse {
            key_meta: meta,
            previous_key_id,
            version: next_version,
            audit_seq: audit.seq,
        })
    }

    /// Revokes a departing employee's KMS grant, revokes a specific `key_id`, and/or
    /// crypto-shreds an entire KEK (`kek_ref`) immediately.
    pub async fn revoke(
        &self,
        admin: &Principal,
        req: KmsRevokeRequest,
    ) -> ServerResult<KmsRevokeResponse> {
        admin.require_org_admin()?;

        let actor_id = req
            .actor_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let key_id = req
            .key_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let kek_ref = req
            .kek_ref
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        if actor_id.is_none() && key_id.is_none() && kek_ref.is_none() {
            return Err(ServerError::BadRequest(
                "kms revoke requires at least one of actorId, keyId, or kekRef".to_string(),
            ));
        }

        if let Some(ref target_actor) = actor_id {
            let target_kek = kek_ref.as_deref().unwrap_or("*");
            self.store
                .revoke_kms_principal(
                    &admin.org_id,
                    target_actor,
                    target_kek,
                    &admin.actor_id,
                    req.reason.as_deref(),
                )
                .await?;
        }

        let mut revoked_key_out = None;
        if let Some(ref target_key) = key_id {
            let found = self
                .store
                .revoke_vault_key(&admin.org_id, target_key)
                .await?;
            if !found {
                return Err(ServerError::NotFound(format!(
                    "vault key '{target_key}' not found in org '{}'",
                    admin.org_id
                )));
            }
            revoked_key_out = Some(target_key.clone());
        }

        // Only shred the KEK itself if actor_id wasn't the sole target OR kek_ref was explicitly given without actor_id
        // Wait: if BOTH actor_id and kek_ref are passed, did the caller want to revoke the actor on that KEK or shred the KEK?
        // Actually: if `actor_id` is None and `kek_ref` is Some -> shred KEK!
        // If `actor_id` is Some AND `kek_ref` is Some AND caller wants both -> wait: what if an admin revokes actor_id on a specific kek_ref?
        // Better: if `actor_id` is None and `kek_ref` is Some, shred KEK. What if someone passes BOTH expecting KEK shredding too?
        // Let's check: revoking an employee doesn't want to shred the whole company's KEK unless explicitly requested;
        // if `actor_id.is_none()` and `kek_ref.is_some()`, shred the KEK!
        let mut shredded_kek_out = None;
        if actor_id.is_none() {
            if let Some(ref target_kek) = kek_ref {
                let shredded = self
                    .store
                    .shred_kek(&admin.org_id, target_kek, &admin.actor_id, req.reason.as_deref())
                    .await?;
                if !shredded {
                    return Err(ServerError::NotFound(format!(
                        "KMS KEK '{target_kek}' not found in org '{}'",
                        admin.org_id
                    )));
                }
                shredded_kek_out = Some(target_kek.clone());
            }
        }

        let resource_id = shredded_kek_out
            .as_deref()
            .or(revoked_key_out.as_deref())
            .or(actor_id.as_deref())
            .unwrap_or("unknown")
            .to_string();

        let action = if shredded_kek_out.is_some() {
            "kms.shred_kek"
        } else if revoked_key_out.is_some() {
            "kms.revoke_key"
        } else {
            "kms.revoke_principal"
        };

        let details = serde_json::json!({
            "revokedActorId": actor_id,
            "revokedKeyId": revoked_key_out,
            "shreddedKekRef": shredded_kek_out,
            "kekRefFilter": kek_ref,
            "reason": req.reason,
        });

        let audit = self
            .store
            .append_audit(NewAuditEntry {
                org_id: admin.org_id.to_string(),
                actor_id: admin.actor_id.clone(),
                action: action.to_string(),
                resource_type: "kms".to_string(),
                resource_id,
                outcome: "allow".to_string(),
                details_json: details.to_string(),
                created_at: now_iso8601_utc(),
            })
            .await?;

        Ok(KmsRevokeResponse {
            revoked_actor_id: actor_id,
            revoked_key_id: revoked_key_out,
            shredded_kek_ref: shredded_kek_out,
            audit_seq: audit.seq,
        })
    }

    /// Unwraps an Enterprise KMS DEK for an authorized, non-revoked caller.
    ///
    /// Immediately returns `403 Forbidden` ([`ServerError::KmsDenied`]) and records a
    /// `kms.unwrap_denied` audit entry if:
    /// - caller lacks project read RBAC permission
    /// - caller's KMS principal grant has been revoked (employee offboarding)
    /// - key belongs to a zero-knowledge E2EE tier
    /// - key status is `Revoked`
    /// - underlying KEK has been revoked or crypto-shredded
    pub async fn unwrap_dek(
        &self,
        caller: &Principal,
        req: KmsUnwrapRequest,
    ) -> ServerResult<KmsUnwrapResponse> {
        let meta = match (req.key_id.as_deref(), req.project_id.as_ref()) {
            (Some(kid), _) => self
                .store
                .get_vault_key(&caller.org_id, kid)
                .await?
                .ok_or_else(|| {
                    ServerError::NotFound(format!(
                        "vault key '{kid}' not found in org '{}'",
                        caller.org_id
                    ))
                })?,
            (None, Some(pid)) => {
                caller.require_project_read(pid.as_str())?;
                let keys = self
                    .store
                    .list_vault_keys_for_scope(&caller.org_id, "project", pid.as_str())
                    .await?;
                keys.into_iter()
                    .find(|k| k.status == VaultKeyStatus::Active)
                    .ok_or_else(|| {
                        ServerError::NotFound(format!(
                            "no active KMS DEK found for project '{pid}' in org '{}'",
                            caller.org_id
                        ))
                    })?
            }
            (None, None) => {
                return Err(ServerError::BadRequest(
                    "kms unwrap requires either keyId or projectId".to_string(),
                ));
            }
        };

        // Enforce per-project RBAC for project-scoped keys
        if let KeyScope::Project(ref pid) = meta.scope {
            if !caller.can_read_project(pid.as_str()) {
                let _ = self
                    .record_unwrap_audit(caller, &meta.key_id, "deny", "missing project RBAC grant")
                    .await;
                return Err(ServerError::KmsDenied(format!(
                    "actor '{}' lacks RBAC permission to unwrap key '{}' for project '{}'",
                    caller.actor_id, meta.key_id, pid
                )));
            }
        } else if !caller.is_org_admin() && caller.project_grants.is_empty() {
            let _ = self
                .record_unwrap_audit(caller, &meta.key_id, "deny", "insufficient org permissions")
                .await;
            return Err(ServerError::KmsDenied(format!(
                "actor '{}' is not authorized to unwrap key '{}'",
                caller.actor_id, meta.key_id
            )));
        }

        // Enforce Zero-Knowledge E2EE boundary
        if meta.enc_tier != EncTier::EnterpriseKms {
            let _ = self
                .record_unwrap_audit(caller, &meta.key_id, "deny", "zero-knowledge E2EE key")
                .await;
            return Err(ServerError::KmsDenied(format!(
                "zero-knowledge boundary: key '{}' uses '{}' and cannot be unwrapped by server",
                meta.key_id, meta.enc_tier
            )));
        }

        // Check immediate principal revocation (offboarding)
        if self
            .store
            .is_kms_principal_revoked(&caller.org_id, &caller.actor_id, &meta.kek_ref)
            .await?
        {
            let _ = self
                .record_unwrap_audit(
                    caller,
                    &meta.key_id,
                    "deny",
                    "principal KMS grant revoked (offboarded)",
                )
                .await;
            return Err(ServerError::KmsDenied(format!(
                "KMS authorization denied: principal '{}' grant has been revoked",
                caller.actor_id
            )));
        }

        // Check DEK status (revoked / shredded)
        if meta.status == VaultKeyStatus::Revoked || meta.wrapped_dek_b64 == CRYPTO_SHREDDED_MARKER
        {
            let _ = self
                .record_unwrap_audit(caller, &meta.key_id, "deny", "DEK revoked or crypto-shredded")
                .await;
            return Err(ServerError::KmsDenied(format!(
                "vault key '{}' has been revoked and cannot be unwrapped",
                meta.key_id
            )));
        }

        // Check KEK status (active vs revoked/shredded)
        let kek_rec = self
            .store
            .get_kek(&caller.org_id, &meta.kek_ref)
            .await?
            .ok_or_else(|| {
                ServerError::KmsDenied(format!("KMS KEK '{}' not found", meta.kek_ref))
            })?;
        if kek_rec.status != KmsKekStatus::Active
            || kek_rec.kek_material_b64 == CRYPTO_SHREDDED_MARKER
        {
            let _ = self
                .record_unwrap_audit(
                    caller,
                    &meta.key_id,
                    "deny",
                    &format!("KEK '{}' is {}", kek_rec.kek_ref, kek_rec.status),
                )
                .await;
            return Err(ServerError::KmsDenied(format!(
                "KMS KEK '{}' has been {} (crypto-shredded)",
                kek_rec.kek_ref, kek_rec.status
            )));
        }

        let kek_bytes = decode_kek_material(&kek_rec)?;
        let wrapped = BASE64_STANDARD
            .decode(&meta.wrapped_dek_b64)
            .map_err(|e| ServerError::Crypto(format!("invalid wrapped_dek_b64: {e}")))?;
        let aad = kms_wrap_aad(&meta.key_id, &meta.scope);
        let dek = aes_gcm_unwrap_dek(&kek_bytes, &wrapped, &aad)?;

        let _ = self
            .record_unwrap_audit(caller, &meta.key_id, "allow", "unwrapped")
            .await?;

        Ok(KmsUnwrapResponse {
            key_id: meta.key_id,
            enc_tier: meta.enc_tier,
            dek_b64: BASE64_STANDARD.encode(*dek),
            kek_ref: meta.kek_ref,
            status: meta.status,
        })
    }

    async fn record_unwrap_audit(
        &self,
        caller: &Principal,
        key_id: &str,
        outcome: &str,
        reason: &str,
    ) -> ServerResult<u64> {
        let action = if outcome == "allow" {
            "kms.unwrap"
        } else {
            "kms.unwrap_denied"
        };
        let entry = self
            .store
            .append_audit(NewAuditEntry {
                org_id: caller.org_id.to_string(),
                actor_id: caller.actor_id.clone(),
                action: action.to_string(),
                resource_type: "vault_key".to_string(),
                resource_id: key_id.to_string(),
                outcome: outcome.to_string(),
                details_json: serde_json::json!({ "reason": reason }).to_string(),
                created_at: now_iso8601_utc(),
            })
            .await?;
        Ok(entry.seq)
    }
}

fn resolve_scope(
    project_id: Option<ProjectId>,
    scope: Option<KeyScope>,
) -> ServerResult<KeyScope> {
    match (scope, project_id) {
        (Some(s), _) => Ok(s),
        (None, Some(pid)) => Ok(KeyScope::Project(pid)),
        (None, None) => Err(ServerError::BadRequest(
            "must specify either projectId or scope for KMS operation".to_string(),
        )),
    }
}

fn parse_key_version(key_id: &str) -> Option<u32> {
    let (_, suffix) = key_id.rsplit_once(":v")?;
    suffix.parse::<u32>().ok()
}

fn now_iso8601_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn kms_wrap_aad(key_id: &str, scope: &KeyScope) -> Vec<u8> {
    let scope_prefix = format_scope_prefix(scope);
    let mut aad = Vec::with_capacity(32 + key_id.len() + scope_prefix.len());
    aad.extend_from_slice(b"huma:dek-wrap:enterprise-kms:v1\0");
    aad.extend_from_slice(key_id.as_bytes());
    aad.push(0x00);
    aad.extend_from_slice(scope_prefix.as_bytes());
    aad
}

fn decode_kek_material(rec: &KmsKekRecord) -> ServerResult<Zeroizing<[u8; 32]>> {
    let bytes = BASE64_STANDARD
        .decode(&rec.kek_material_b64)
        .map_err(|e| ServerError::Crypto(format!("invalid KEK material base64: {e}")))?;
    if bytes.len() != 32 {
        return Err(ServerError::Crypto(format!(
            "invalid KEK length: expected 32 bytes, got {}",
            bytes.len()
        )));
    }
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&bytes);
    Ok(out)
}

fn aes_gcm_wrap_dek(kek: &[u8; 32], dek: &[u8; DEK_LEN], aad: &[u8]) -> ServerResult<Vec<u8>> {
    let mut nonce = [0u8; WRAP_NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);

    let mut buf = Zeroizing::new(dek.to_vec());
    let cipher = Aes256Gcm::new_from_slice(kek)
        .map_err(|e| ServerError::Crypto(format!("AES-256-GCM init failed: {e}")))?;
    let tag = cipher
        .encrypt_in_place_detached(Nonce::from_slice(&nonce), aad, &mut buf)
        .map_err(|_| ServerError::Crypto("Enterprise KMS DEK wrap failed".to_string()))?;

    let mut out = Vec::with_capacity(1 + WRAP_NONCE_LEN + WRAP_TAG_LEN + DEK_LEN);
    out.push(WRAP_VERSION);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(tag.as_slice());
    out.extend_from_slice(&buf);
    Ok(out)
}

fn aes_gcm_unwrap_dek(
    kek: &[u8; 32],
    wrapped: &[u8],
    aad: &[u8],
) -> ServerResult<Zeroizing<[u8; DEK_LEN]>> {
    let expected = 1 + WRAP_NONCE_LEN + WRAP_TAG_LEN + DEK_LEN;
    if wrapped.len() != expected || wrapped[0] != WRAP_VERSION {
        return Err(ServerError::Crypto(
            "invalid wrapped DEK envelope format".to_string(),
        ));
    }
    let nonce = Nonce::from_slice(&wrapped[1..1 + WRAP_NONCE_LEN]);
    let tag = Tag::from_slice(&wrapped[1 + WRAP_NONCE_LEN..1 + WRAP_NONCE_LEN + WRAP_TAG_LEN]);
    let mut buf = Zeroizing::new(wrapped[1 + WRAP_NONCE_LEN + WRAP_TAG_LEN..].to_vec());

    let cipher = Aes256Gcm::new_from_slice(kek)
        .map_err(|e| ServerError::Crypto(format!("AES-256-GCM init failed: {e}")))?;
    cipher
        .decrypt_in_place_detached(nonce, aad, &mut buf, tag)
        .map_err(|_| ServerError::KmsDenied("Enterprise KMS DEK authentication failed".to_string()))?;

    let mut dek = Zeroizing::new([0u8; DEK_LEN]);
    dek.copy_from_slice(&buf);
    Ok(dek)
}
