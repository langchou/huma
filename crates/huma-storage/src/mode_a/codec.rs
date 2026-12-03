//! Transparent Mode A wire framing (`HUMAENC2` envelope encryption / Zstd framing) and
//! `v2/vault.json` encryption mismatch guards.
//!
//! Security invariant: a plaintext client MUST NEVER write plaintext objects into an encrypted
//! vault or silently accept plaintext inside an encrypted vault.

use crate::mode_a::layout::{VaultManifest, VAULT_PROTOCOL_VERSION};
use crate::{StorageError, StorageResult};
use chrono::Utc;
use huma_core::crypto::envelope::{
    decrypt_humaenc2, encrypt_humaenc2_with_level, has_humaenc2_magic,
    HUMAENC2_MAX_DECOMPRESSED_BYTES,
};
use huma_core::model::{EncTier, KeyScope, VaultKeyMeta};
use huma_core::traits::KeyProvider;
use std::fmt;
use std::io::{Cursor, Read};
use std::sync::Arc;

/// Standard Zstd frame magic (`0xFD2FB528` little-endian).
const ZSTD_FRAME_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

/// Encryption policy for a [`crate::mode_a::ModeACatalog`] instance.
#[derive(Clone, Default)]
pub enum VaultEncryptionConfig {
    /// Unencrypted Mode A vault (`.hwal` and `.hepoch` are Zstd-framed; `.hpack`/`.hchk` stored directly).
    #[default]
    Plaintext,
    /// Authenticated `HUMAENC2` envelope-encrypted vault (AES-256-GCM + optional inner Zstd).
    Encrypted {
        key_provider: Arc<dyn KeyProvider>,
        key_scope: KeyScope,
        enc_tier: EncTier,
        key_hint: Option<String>,
        vault_keys: Vec<VaultKeyMeta>,
    },
}

impl fmt::Debug for VaultEncryptionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plaintext => f.write_str("VaultEncryptionConfig::Plaintext"),
            Self::Encrypted {
                key_scope,
                enc_tier,
                key_hint,
                vault_keys,
                ..
            } => f
                .debug_struct("VaultEncryptionConfig::Encrypted")
                .field("key_scope", key_scope)
                .field("enc_tier", enc_tier)
                .field("key_hint", key_hint)
                .field("vault_keys_count", &vault_keys.len())
                .finish(),
        }
    }
}

impl VaultEncryptionConfig {
    pub fn plaintext() -> Self {
        Self::Plaintext
    }

    pub fn encrypted(
        key_provider: Arc<dyn KeyProvider>,
        key_scope: KeyScope,
        enc_tier: EncTier,
        key_hint: Option<String>,
    ) -> Self {
        Self::Encrypted {
            key_provider,
            key_scope,
            enc_tier,
            key_hint,
            vault_keys: Vec::new(),
        }
    }

    pub fn with_vault_keys(mut self, keys: Vec<VaultKeyMeta>) -> Self {
        if let Self::Encrypted {
            ref mut vault_keys, ..
        } = self
        {
            *vault_keys = keys;
        }
        self
    }

    pub fn is_encrypted(&self) -> bool {
        matches!(self, Self::Encrypted { .. })
    }

    /// Builds the initial `v2/vault.json` [`VaultManifest`] for a brand-new remote vault.
    pub async fn build_initial_manifest(&self) -> StorageResult<VaultManifest> {
        let created_at = Utc::now().to_rfc3339();
        match self {
            Self::Plaintext => Ok(VaultManifest {
                protocol_version: VAULT_PROTOCOL_VERSION,
                encrypted: false,
                enc_tier: None,
                key_id: None,
                key_hint: None,
                vault_keys: Vec::new(),
                created_at,
            }),
            Self::Encrypted {
                key_provider,
                key_scope,
                enc_tier,
                key_hint,
                vault_keys,
            } => {
                let dek = key_provider
                    .active_dek(key_scope)
                    .await
                    .map_err(|e| StorageError::Auth(format!("failed resolving active DEK: {e}")))?;
                Ok(VaultManifest {
                    protocol_version: VAULT_PROTOCOL_VERSION,
                    encrypted: true,
                    enc_tier: Some(*enc_tier),
                    key_id: Some(dek.key_id.clone()),
                    key_hint: key_hint.clone(),
                    vault_keys: vault_keys.clone(),
                    created_at,
                })
            }
        }
    }

    /// Validates that `manifest` (`v2/vault.json`) matches this client's encryption configuration
    /// and that the configured `KeyProvider` can unwrap the vault's DEK (fail-fast wrong-key check).
    pub async fn validate_manifest(&self, manifest: &VaultManifest) -> StorageResult<()> {
        if manifest.protocol_version != VAULT_PROTOCOL_VERSION {
            return Err(StorageError::InvalidConfig(format!(
                "unsupported vault protocol version {}: expected {VAULT_PROTOCOL_VERSION}",
                manifest.protocol_version
            )));
        }

        match self {
            Self::Plaintext => {
                if manifest.encrypted {
                    return Err(StorageError::Auth(
                        "remote vault is HUMAENC2 encrypted; refusing plaintext read/write (configure a KeyProvider)".to_string(),
                    ));
                }
                Ok(())
            }
            Self::Encrypted {
                key_provider,
                enc_tier,
                ..
            } => {
                if !manifest.encrypted {
                    return Err(StorageError::InvalidConfig(
                        "remote vault is unencrypted; refusing to mix HUMAENC2 ciphertext into a plaintext vault".to_string(),
                    ));
                }
                if let Some(remote_tier) = manifest.enc_tier {
                    if remote_tier != *enc_tier {
                        return Err(StorageError::Auth(format!(
                            "vault encryption tier mismatch: remote uses '{remote_tier}', local configured '{enc_tier}'"
                        )));
                    }
                }
                if let Some(ref key_id) = manifest.key_id {
                    key_provider.resolve_dek(key_id).await.map_err(|e| {
                        StorageError::Auth(format!(
                            "cannot unlock encrypted vault key '{key_id}': {e}"
                        ))
                    })?;
                }
                Ok(())
            }
        }
    }

    /// Encodes an already-compressed binary CAS object (`.hchk` or `.hpack`) for remote upload.
    ///
    /// When encrypted, wraps in `HUMAENC2` without redundant double-Zstd compression.
    pub async fn encode_cas_object(&self, cas_wire: &[u8]) -> StorageResult<Vec<u8>> {
        match self {
            Self::Plaintext => Ok(cas_wire.to_vec()),
            Self::Encrypted {
                key_provider,
                key_scope,
                ..
            } => {
                let dek = key_provider
                    .active_dek(key_scope)
                    .await
                    .map_err(|e| StorageError::Auth(format!("failed obtaining active DEK: {e}")))?;
                encrypt_humaenc2_with_level(cas_wire, &dek, false, 3)
                    .map_err(|e| StorageError::Auth(format!("HUMAENC2 encryption failed: {e}")))
            }
        }
    }

    /// Decodes a downloaded `.hchk` or `.hpack` object back into raw CAS wire bytes.
    pub async fn decode_cas_object(&self, remote_bytes: &[u8]) -> StorageResult<Vec<u8>> {
        let is_enc = has_humaenc2_magic(remote_bytes);
        match (self, is_enc) {
            (Self::Plaintext, false) => Ok(remote_bytes.to_vec()),
            (Self::Plaintext, true) => Err(StorageError::Auth(
                "remote CAS object is HUMAENC2 encrypted; decryption key required".to_string(),
            )),
            (Self::Encrypted { .. }, false) => Err(StorageError::Auth(
                "encryption mismatch: expected HUMAENC2 object in encrypted vault, found plaintext"
                    .to_string(),
            )),
            (Self::Encrypted { key_provider, .. }, true) => {
                decrypt_humaenc2(remote_bytes, key_provider.as_ref())
                    .await
                    .map_err(|e| StorageError::Auth(format!("HUMAENC2 decryption failed: {e}")))
            }
        }
    }

    /// Encodes a JSON document (`.hwal` or `.hepoch`) with Zstd compression at `zstd_level`
    /// (and `HUMAENC2` envelope encryption when enabled).
    pub async fn encode_document(&self, json_bytes: &[u8], zstd_level: i32) -> StorageResult<Vec<u8>> {
        match self {
            Self::Plaintext => zstd::bulk::compress(json_bytes, zstd_level)
                .map_err(|e| StorageError::Serialization(format!("Zstd compression failed: {e}"))),
            Self::Encrypted {
                key_provider,
                key_scope,
                ..
            } => {
                let dek = key_provider
                    .active_dek(key_scope)
                    .await
                    .map_err(|e| StorageError::Auth(format!("failed obtaining active DEK: {e}")))?;
                encrypt_humaenc2_with_level(json_bytes, &dek, true, zstd_level)
                    .map_err(|e| StorageError::Auth(format!("HUMAENC2 encryption failed: {e}")))
            }
        }
    }

    /// Decodes a downloaded `.hwal` or `.hepoch` document back into UTF-8 JSON bytes.
    pub async fn decode_document(&self, remote_bytes: &[u8]) -> StorageResult<Vec<u8>> {
        let is_enc = has_humaenc2_magic(remote_bytes);
        match (self, is_enc) {
            (Self::Plaintext, true) => Err(StorageError::Auth(
                "remote WAL/Epoch is HUMAENC2 encrypted; decryption key required".to_string(),
            )),
            (Self::Encrypted { .. }, false) => Err(StorageError::Auth(
                "encryption mismatch: expected HUMAENC2 WAL/Epoch in encrypted vault, found plaintext"
                    .to_string(),
            )),
            (Self::Encrypted { key_provider, .. }, true) => {
                decrypt_humaenc2(remote_bytes, key_provider.as_ref())
                    .await
                    .map_err(|e| StorageError::Auth(format!("HUMAENC2 decryption failed: {e}")))
            }
            (Self::Plaintext, false) => {
                if remote_bytes.len() >= 4 && remote_bytes[..4] == ZSTD_FRAME_MAGIC {
                    decompress_zstd_bounded(remote_bytes)
                } else {
                    Ok(remote_bytes.to_vec())
                }
            }
        }
    }
}

fn decompress_zstd_bounded(compressed: &[u8]) -> StorageResult<Vec<u8>> {
    let decoder = zstd::stream::read::Decoder::new(Cursor::new(compressed))
        .map_err(|e| StorageError::Serialization(format!("invalid Zstd stream: {e}")))?;
    let mut out = Vec::new();
    let limit = (HUMAENC2_MAX_DECOMPRESSED_BYTES as u64).saturating_add(1);
    decoder
        .take(limit)
        .read_to_end(&mut out)
        .map_err(|e| StorageError::Serialization(format!("Zstd decompression failed: {e}")))?;
    if out.len() > HUMAENC2_MAX_DECOMPRESSED_BYTES {
        return Err(StorageError::Serialization(format!(
            "decompressed document exceeds maximum allowed size ({HUMAENC2_MAX_DECOMPRESSED_BYTES} bytes)"
        )));
    }
    Ok(out)
}
