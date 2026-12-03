//! Dual-tier `HUMAENC2` [`KeyProvider`] implementations (`PHASE1_SPEC.md` §4.3, §5.1, ADR-10):
//!
//! 1. [`PassphraseKeyProvider`] (`TierId = 0x01`): Argon2id KDF -> 256-bit KEK -> AES-256-GCM wrapped DEKs.
//! 2. [`X25519KeyProvider`] (`TierId = 0x02`): Multi-recipient ephemeral X25519 ECDH + HKDF-SHA256 + AES-256-GCM DEK envelopes.
//! 3. [`EnterpriseKmsKeyProvider`] (`TierId = 0x03`): Pluggable [`KmsBackend`] trait + [`LocalMockKmsBackend`] supporting KEK & principal revocation and rotation.

use crate::error::{CoreError, CoreResult};
use crate::hash::sha256_hex;
use crate::model::{EncTier, KeyScope, VaultKeyMeta, VaultKeyStatus};
use crate::traits::{ActiveDek, KeyProvider};
use aes_gcm::{
    aead::{AeadInPlace, KeyInit},
    Aes256Gcm, Nonce, Tag,
};
use argon2::{Algorithm, Argon2, Params as Argon2RawParams, Version as Argon2Version};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chrono::{SecondsFormat, Utc};
use hkdf::Hkdf;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, RwLock};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const WRAP_NONCE_LEN: usize = 12;
const WRAP_TAG_LEN: usize = 16;
const DEK_LEN: usize = 32;
const PASSPHRASE_WRAP_VERSION: u8 = 0x01;
const KMS_MOCK_WRAP_VERSION: u8 = 0x01;
const X25519_ENVELOPE_VERSION: u8 = 0x01;

// ---------------------------------------------------------------------------
// Shared KeyScope / VaultKeyMeta Helpers
// ---------------------------------------------------------------------------

/// Canonical scope prefix used for versioned `key_id` strings (`vault:<id>`, `proj:<id>`, `sess:<id>`).
pub fn format_scope_prefix(scope: &KeyScope) -> String {
    match scope {
        KeyScope::Vault(id) => format!("vault:{id}"),
        KeyScope::Project(id) => format!("proj:{id}"),
        KeyScope::Session(id) => format!("sess:{id}"),
    }
}

/// Formats a versioned `key_id` such as `proj:git-8f91a2c3d4e5f607:v1`.
pub fn format_versioned_key_id(scope: &KeyScope, version: u32) -> String {
    format!("{}:v{version}", format_scope_prefix(scope))
}

fn parse_key_version(key_id: &str) -> Option<u32> {
    let (_, suffix) = key_id.rsplit_once(":v")?;
    suffix.parse::<u32>().ok()
}

fn now_iso8601_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn generate_random_dek() -> Zeroizing<[u8; DEK_LEN]> {
    let mut dek = Zeroizing::new([0u8; DEK_LEN]);
    OsRng.fill_bytes(&mut *dek);
    dek
}

fn aes_gcm_wrap_32(
    kek: &[u8; 32],
    dek: &[u8; DEK_LEN],
    aad: &[u8],
    version_byte: u8,
) -> CoreResult<Vec<u8>> {
    let mut nonce = [0u8; WRAP_NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);

    let mut buf = Zeroizing::new(dek.to_vec());
    let cipher = Aes256Gcm::new_from_slice(kek)
        .map_err(|e| CoreError::Crypto(format!("AES-256-GCM init failed: {e}")))?;
    let tag = cipher
        .encrypt_in_place_detached(Nonce::from_slice(&nonce), aad, &mut buf)
        .map_err(|_| CoreError::Crypto("DEK AES-256-GCM wrap failed".to_string()))?;

    let mut out = Vec::with_capacity(1 + WRAP_NONCE_LEN + WRAP_TAG_LEN + DEK_LEN);
    out.push(version_byte);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(tag.as_slice());
    out.extend_from_slice(&buf);
    Ok(out)
}

fn aes_gcm_unwrap_32(
    kek: &[u8; 32],
    wrapped: &[u8],
    aad: &[u8],
    expected_version: u8,
    context_label: &str,
) -> CoreResult<[u8; DEK_LEN]> {
    let expected_len = 1 + WRAP_NONCE_LEN + WRAP_TAG_LEN + DEK_LEN;
    if wrapped.len() != expected_len {
        return Err(CoreError::Crypto(format!(
            "invalid {context_label} wrapped DEK length: expected {expected_len}, got {}",
            wrapped.len()
        )));
    }
    if wrapped[0] != expected_version {
        return Err(CoreError::Crypto(format!(
            "unsupported {context_label} wrapped DEK version: 0x{:02x}",
            wrapped[0]
        )));
    }

    let nonce = Nonce::from_slice(&wrapped[1..1 + WRAP_NONCE_LEN]);
    let tag = Tag::from_slice(&wrapped[1 + WRAP_NONCE_LEN..1 + WRAP_NONCE_LEN + WRAP_TAG_LEN]);
    let mut buf = Zeroizing::new(wrapped[1 + WRAP_NONCE_LEN + WRAP_TAG_LEN..].to_vec());

    let cipher = Aes256Gcm::new_from_slice(kek)
        .map_err(|e| CoreError::Crypto(format!("AES-256-GCM init failed: {e}")))?;
    cipher
        .decrypt_in_place_detached(nonce, aad, &mut buf, tag)
        .map_err(|_| {
            CoreError::Crypto(format!(
                "{context_label} DEK unwrap failed: wrong key material or tampered wrap envelope"
            ))
        })?;

    let mut dek = [0u8; DEK_LEN];
    dek.copy_from_slice(&buf);
    Ok(dek)
}

#[derive(Debug, Default)]
struct KeyMetaStore {
    by_id: HashMap<String, VaultKeyMeta>,
    /// Active key_id per scope prefix (`proj:<id>` -> `proj:<id>:v2`).
    active_by_scope: HashMap<String, String>,
    /// Highest version number allocated per scope prefix.
    max_version_by_scope: HashMap<String, u32>,
}

impl KeyMetaStore {
    fn import(&mut self, metas: Vec<VaultKeyMeta>) {
        for meta in metas {
            let scope_key = format_scope_prefix(&meta.scope);
            if let Some(ver) = parse_key_version(&meta.key_id) {
                let entry = self.max_version_by_scope.entry(scope_key.clone()).or_insert(0);
                if ver > *entry {
                    *entry = ver;
                }
            }
            if meta.status == VaultKeyStatus::Active {
                self.active_by_scope.insert(scope_key, meta.key_id.clone());
            }
            self.by_id.insert(meta.key_id.clone(), meta);
        }
    }

    fn export(&self) -> Vec<VaultKeyMeta> {
        let mut out: Vec<VaultKeyMeta> = self.by_id.values().cloned().collect();
        out.sort_by(|a, b| a.key_id.cmp(&b.key_id));
        out
    }

    fn next_version(&self, scope: &KeyScope) -> u32 {
        let scope_key = format_scope_prefix(scope);
        self.max_version_by_scope
            .get(&scope_key)
            .copied()
            .unwrap_or(0)
            .saturating_add(1)
    }

    fn active_meta(&self, scope: &KeyScope) -> Option<&VaultKeyMeta> {
        let scope_key = format_scope_prefix(scope);
        let key_id = self.active_by_scope.get(&scope_key)?;
        self.by_id.get(key_id)
    }

    fn has_any_for_scope(&self, scope: &KeyScope) -> bool {
        let scope_key = format_scope_prefix(scope);
        self.max_version_by_scope.get(&scope_key).copied().unwrap_or(0) > 0
    }

    fn record_new_active(&mut self, scope: &KeyScope, version: u32, meta: VaultKeyMeta) {
        let scope_key = format_scope_prefix(scope);
        if let Some(prev_id) = self.active_by_scope.get(&scope_key).cloned() {
            if let Some(prev) = self.by_id.get_mut(&prev_id) {
                if prev.status == VaultKeyStatus::Active {
                    prev.status = VaultKeyStatus::Rotated;
                }
            }
        }
        let max_v = self.max_version_by_scope.entry(scope_key.clone()).or_insert(0);
        if version > *max_v {
            *max_v = version;
        }
        self.active_by_scope.insert(scope_key, meta.key_id.clone());
        self.by_id.insert(meta.key_id.clone(), meta);
    }

    fn revoke(&mut self, key_id: &str) -> CoreResult<()> {
        let meta = self.by_id.get_mut(key_id).ok_or_else(|| CoreError::NotFound {
            entity: "vault_key",
            id: key_id.to_string(),
        })?;
        meta.status = VaultKeyStatus::Revoked;
        let scope_key = format_scope_prefix(&meta.scope);
        if self.active_by_scope.get(&scope_key).map(String::as_str) == Some(key_id) {
            self.active_by_scope.remove(&scope_key);
        }
        Ok(())
    }

    fn get_resolvable(&self, key_id: &str) -> CoreResult<&VaultKeyMeta> {
        let meta = self.by_id.get(key_id).ok_or_else(|| CoreError::NotFound {
            entity: "vault_key",
            id: key_id.to_string(),
        })?;
        if meta.status == VaultKeyStatus::Revoked {
            return Err(CoreError::Crypto(format!(
                "vault key '{key_id}' has been revoked and cannot decrypt objects"
            )));
        }
        Ok(meta)
    }
}

// ---------------------------------------------------------------------------
// Tier 1 (0x01): PassphraseKeyProvider (Argon2id -> KEK -> AES-256-GCM DEK)
// ---------------------------------------------------------------------------

/// Configurable Argon2id KDF cost parameters for [`PassphraseKeyProvider`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Argon2Config {
    /// Memory cost in KiB (OWASP recommended default: 19,456 KiB = 19 MiB).
    pub m_cost_kib: u32,
    /// Time cost / iterations (OWASP recommended default: 2).
    pub t_cost: u32,
    /// Parallelism lanes (default: 1).
    pub p_cost: u32,
}

impl Argon2Config {
    /// OWASP recommended Argon2id parameters (`m=19456 KiB, t=2, p=1`).
    pub const fn standard() -> Self {
        Self {
            m_cost_kib: 19_456,
            t_cost: 2,
            p_cost: 1,
        }
    }

    /// Lightweight Argon2id parameters intended only for unit/integration tests
    /// where many derivations run under unoptimized debug builds.
    pub const fn fast_for_tests() -> Self {
        Self {
            m_cost_kib: 256,
            t_cost: 1,
            p_cost: 1,
        }
    }

    fn to_raw_params(self) -> CoreResult<Argon2RawParams> {
        Argon2RawParams::new(self.m_cost_kib, self.t_cost, self.p_cost, Some(32))
            .map_err(|e| CoreError::Crypto(format!("invalid Argon2id parameters: {e}")))
    }
}

impl Default for Argon2Config {
    fn default() -> Self {
        Self::standard()
    }
}

/// Zero-Knowledge E2EE passphrase key provider (`TierId = 0x01`).
///
/// Derives a 256-bit KEK from the user's passphrase via **Argon2id** (`v0x13`)
/// and wraps/unwraps per-scope 256-bit DEKs as [`VaultKeyMeta`] records.
pub struct PassphraseKeyProvider {
    passphrase: Zeroizing<Vec<u8>>,
    active_kek_ref: String,
    active_salt: [u8; 16],
    kek_cache: RwLock<HashMap<String, Zeroizing<[u8; 32]>>>,
    store: RwLock<KeyMetaStore>,
}

impl fmt::Debug for PassphraseKeyProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PassphraseKeyProvider")
            .field("active_kek_ref", &self.active_kek_ref)
            .field("passphrase", &"<redacted>")
            .finish()
    }
}

impl PassphraseKeyProvider {
    /// Creates a new provider with a fresh random 16-byte salt and standard Argon2id parameters.
    pub fn new(passphrase: impl AsRef<str>) -> CoreResult<Self> {
        let mut salt = [0u8; 16];
        OsRng.fill_bytes(&mut salt);
        Self::with_salt_and_config(passphrase, salt, Argon2Config::standard(), Vec::new())
    }

    /// Creates a new provider with a fresh random 16-byte salt and explicit [`Argon2Config`].
    pub fn with_config(passphrase: impl AsRef<str>, config: Argon2Config) -> CoreResult<Self> {
        let mut salt = [0u8; 16];
        OsRng.fill_bytes(&mut salt);
        Self::with_salt_and_config(passphrase, salt, config, Vec::new())
    }

    /// Re-opens an existing passphrase vault from a saved salt, Argon2id config, and [`VaultKeyMeta`] list.
    pub fn with_salt_and_config(
        passphrase: impl AsRef<str>,
        salt: [u8; 16],
        config: Argon2Config,
        initial_keys: Vec<VaultKeyMeta>,
    ) -> CoreResult<Self> {
        let raw_pass = passphrase.as_ref();
        if raw_pass.is_empty() {
            return Err(CoreError::Crypto(
                "passphrase cannot be empty for PassphraseKeyProvider".to_string(),
            ));
        }

        let kek_ref = format_argon2_kek_ref(config, &salt);
        let kek = derive_argon2id_kek(raw_pass.as_bytes(), &salt, config)?;

        let mut kek_cache = HashMap::new();
        kek_cache.insert(kek_ref.clone(), kek);

        let mut store = KeyMetaStore::default();
        store.import(initial_keys);

        Ok(Self {
            passphrase: Zeroizing::new(raw_pass.as_bytes().to_vec()),
            active_kek_ref: kek_ref,
            active_salt: salt,
            kek_cache: RwLock::new(kek_cache),
            store: RwLock::new(store),
        })
    }

    /// Returns the `kek_ref` identifier stored in `VaultKeyMeta.kek_ref` (`argon2id:v19:m=...,t=...,p=...:<saltHex>`).
    pub fn kek_ref(&self) -> &str {
        &self.active_kek_ref
    }

    /// Returns the 16-byte salt associated with the active KEK.
    pub fn salt(&self) -> [u8; 16] {
        self.active_salt
    }

    /// Exports all managed [`VaultKeyMeta`] records for persistence in SQLite `vault_keys`.
    pub fn export_key_metas(&self) -> Vec<VaultKeyMeta> {
        self.store
            .read()
            .expect("PassphraseKeyProvider store lock poisoned")
            .export()
    }

    /// Imports persisted [`VaultKeyMeta`] records into this provider.
    pub fn import_key_metas(&self, metas: Vec<VaultKeyMeta>) {
        self.store
            .write()
            .expect("PassphraseKeyProvider store lock poisoned")
            .import(metas);
    }

    /// Marks `key_id` as revoked so future `resolve_dek` calls fail.
    pub fn revoke_key(&self, key_id: &str) -> CoreResult<()> {
        self.store
            .write()
            .expect("PassphraseKeyProvider store lock poisoned")
            .revoke(key_id)
    }

    fn derive_or_cached_kek(&self, kek_ref: &str) -> CoreResult<Zeroizing<[u8; 32]>> {
        if let Some(cached) = self
            .kek_cache
            .read()
            .expect("kek_cache lock poisoned")
            .get(kek_ref)
        {
            return Ok(cached.clone());
        }

        let (config, salt) = parse_argon2_kek_ref(kek_ref)?;
        let derived = derive_argon2id_kek(&self.passphrase, &salt, config)?;
        self.kek_cache
            .write()
            .expect("kek_cache lock poisoned")
            .insert(kek_ref.to_string(), derived.clone());
        Ok(derived)
    }

    fn wrap_aad(key_id: &str, kek_ref: &str) -> Vec<u8> {
        let mut aad = Vec::with_capacity(32 + key_id.len() + kek_ref.len());
        aad.extend_from_slice(b"huma:dek-wrap:passphrase:v1\0");
        aad.extend_from_slice(key_id.as_bytes());
        aad.push(0x00);
        aad.extend_from_slice(kek_ref.as_bytes());
        aad
    }

    fn provision_version(&self, scope: &KeyScope, version: u32) -> CoreResult<ActiveDek> {
        let key_id = format_versioned_key_id(scope, version);
        let dek = generate_random_dek();
        let kek = self.derive_or_cached_kek(&self.active_kek_ref)?;
        let aad = Self::wrap_aad(&key_id, &self.active_kek_ref);
        let wrapped = aes_gcm_wrap_32(&kek, &dek, &aad, PASSPHRASE_WRAP_VERSION)?;

        let meta = VaultKeyMeta {
            key_id: key_id.clone(),
            scope: scope.clone(),
            enc_tier: EncTier::E2eePassphrase,
            wrapped_dek_b64: BASE64_STANDARD.encode(wrapped),
            kek_ref: self.active_kek_ref.clone(),
            status: VaultKeyStatus::Active,
            created_at: now_iso8601_utc(),
        };

        self.store
            .write()
            .expect("store lock poisoned")
            .record_new_active(scope, version, meta);

        Ok(ActiveDek {
            key_id,
            tier: EncTier::E2eePassphrase,
            key: *dek,
        })
    }

    fn unwrap_meta(&self, meta: &VaultKeyMeta) -> CoreResult<[u8; DEK_LEN]> {
        if meta.enc_tier != EncTier::E2eePassphrase {
            return Err(CoreError::Crypto(format!(
                "key '{}' belongs to tier '{}', not e2ee_passphrase",
                meta.key_id, meta.enc_tier
            )));
        }
        let wrapped = BASE64_STANDARD
            .decode(&meta.wrapped_dek_b64)
            .map_err(|e| CoreError::Crypto(format!("invalid base64 wrapped DEK: {e}")))?;
        let kek = self.derive_or_cached_kek(&meta.kek_ref)?;
        let aad = Self::wrap_aad(&meta.key_id, &meta.kek_ref);
        aes_gcm_unwrap_32(&kek, &wrapped, &aad, PASSPHRASE_WRAP_VERSION, "passphrase")
    }
}

#[async_trait::async_trait]
impl KeyProvider for PassphraseKeyProvider {
    async fn active_dek(&self, scope: &KeyScope) -> CoreResult<ActiveDek> {
        let existing = {
            let store = self.store.read().expect("store lock poisoned");
            if let Some(meta) = store.active_meta(scope) {
                Some(meta.clone())
            } else if store.has_any_for_scope(scope) {
                return Err(CoreError::Crypto(format!(
                    "no active passphrase DEK for scope '{}' (previous key was revoked; call rotate_dek)",
                    format_scope_prefix(scope)
                )));
            } else {
                None
            }
        };

        if let Some(meta) = existing {
            let key = self.unwrap_meta(&meta)?;
            return Ok(ActiveDek {
                key_id: meta.key_id,
                tier: EncTier::E2eePassphrase,
                key,
            });
        }

        // Lazily provision v1 for a brand-new scope.
        let version = self.store.read().expect("store lock poisoned").next_version(scope);
        self.provision_version(scope, version)
    }

    async fn resolve_dek(&self, key_id: &str) -> CoreResult<[u8; 32]> {
        let meta = self
            .store
            .read()
            .expect("store lock poisoned")
            .get_resolvable(key_id)?
            .clone();
        self.unwrap_meta(&meta)
    }

    async fn rotate_dek(&self, scope: &KeyScope) -> CoreResult<ActiveDek> {
        let next_ver = self
            .store
            .read()
            .expect("store lock poisoned")
            .next_version(scope);
        self.provision_version(scope, next_ver)
    }
}

fn format_argon2_kek_ref(config: Argon2Config, salt: &[u8; 16]) -> String {
    format!(
        "argon2id:v19:m={},t={},p={}:{}",
        config.m_cost_kib,
        config.t_cost,
        config.p_cost,
        hex::encode(salt)
    )
}

fn parse_argon2_kek_ref(kek_ref: &str) -> CoreResult<(Argon2Config, [u8; 16])> {
    let parts: Vec<&str> = kek_ref.split(':').collect();
    if parts.len() != 4 || parts[0] != "argon2id" || parts[1] != "v19" {
        return Err(CoreError::Crypto(format!(
            "invalid Argon2id kek_ref format: '{kek_ref}'"
        )));
    }
    let mut m_cost = None;
    let mut t_cost = None;
    let mut p_cost = None;
    for kv in parts[2].split(',') {
        let (k, v) = kv.split_once('=').ok_or_else(|| {
            CoreError::Crypto(format!("malformed Argon2id param '{kv}' in '{kek_ref}'"))
        })?;
        let parsed = v.parse::<u32>().map_err(|e| {
            CoreError::Crypto(format!("invalid Argon2id integer '{v}' in '{kek_ref}': {e}"))
        })?;
        match k {
            "m" => m_cost = Some(parsed),
            "t" => t_cost = Some(parsed),
            "p" => p_cost = Some(parsed),
            _ => {
                return Err(CoreError::Crypto(format!(
                    "unknown Argon2id parameter '{k}' in '{kek_ref}'"
                )))
            }
        }
    }
    let salt_vec = hex::decode(parts[3])
        .map_err(|e| CoreError::Crypto(format!("invalid hex salt in kek_ref: {e}")))?;
    if salt_vec.len() != 16 {
        return Err(CoreError::Crypto(format!(
            "invalid Argon2id salt length in kek_ref: expected 16, got {}",
            salt_vec.len()
        )));
    }
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&salt_vec);

    let config = Argon2Config {
        m_cost_kib: m_cost.ok_or_else(|| CoreError::Crypto("missing m_cost in kek_ref".into()))?,
        t_cost: t_cost.ok_or_else(|| CoreError::Crypto("missing t_cost in kek_ref".into()))?,
        p_cost: p_cost.ok_or_else(|| CoreError::Crypto("missing p_cost in kek_ref".into()))?,
    };
    Ok((config, salt))
}

fn derive_argon2id_kek(
    passphrase: &[u8],
    salt: &[u8; 16],
    config: Argon2Config,
) -> CoreResult<Zeroizing<[u8; 32]>> {
    let params = config.to_raw_params()?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Argon2Version::V0x13, params);
    let mut kek = Zeroizing::new([0u8; 32]);
    argon2
        .hash_password_into(passphrase, salt, &mut *kek)
        .map_err(|e| CoreError::Crypto(format!("Argon2id key derivation failed: {e}")))?;
    Ok(kek)
}

// ---------------------------------------------------------------------------
// Tier 2 (0x02): X25519KeyProvider (Multi-Recipient Ephemeral ECDH + HKDF-SHA256)
// ---------------------------------------------------------------------------

/// Local X25519 private identity (automatically zeroized on drop).
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct X25519Identity {
    pub recipient_id: String,
    secret_bytes: [u8; 32],
}

impl fmt::Debug for X25519Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("X25519Identity")
            .field("recipient_id", &self.recipient_id)
            .field("public_key_hex", &hex::encode(self.public_key()))
            .field("secret_bytes", &"<redacted 32B>")
            .finish()
    }
}

impl X25519Identity {
    /// Generates a new random X25519 identity using OS CSPRNG.
    pub fn generate(recipient_id: impl Into<String>) -> Self {
        let mut raw = [0u8; 32];
        OsRng.fill_bytes(&mut raw);
        Self {
            recipient_id: recipient_id.into(),
            secret_bytes: raw,
        }
    }

    /// Reconstructs an X25519 identity from persisted 32-byte private key material.
    pub fn from_secret_bytes(recipient_id: impl Into<String>, secret_bytes: [u8; 32]) -> Self {
        Self {
            recipient_id: recipient_id.into(),
            secret_bytes,
        }
    }

    /// Derives the 32-byte X25519 public key corresponding to this private identity.
    pub fn public_key(&self) -> [u8; 32] {
        let static_secret = StaticSecret::from(self.secret_bytes);
        PublicKey::from(&static_secret).to_bytes()
    }

    /// Converts this identity into its public [`X25519Recipient`] descriptor.
    pub fn to_recipient(&self) -> X25519Recipient {
        X25519Recipient {
            recipient_id: self.recipient_id.clone(),
            public_key: self.public_key(),
        }
    }

    /// Returns a 16-char lowercase hex SHA-256 fingerprint of this identity's public key.
    pub fn fingerprint(&self) -> String {
        let pk = self.public_key();
        sha256_hex(&pk)[..16].to_string()
    }

    fn static_secret(&self) -> StaticSecret {
        StaticSecret::from(self.secret_bytes)
    }
}

/// Public recipient descriptor for multi-recipient X25519 E2EE vaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct X25519Recipient {
    pub recipient_id: String,
    pub public_key: [u8; 32],
}

impl X25519Recipient {
    pub fn public_key_hex(&self) -> String {
        hex::encode(self.public_key)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct X25519RecipientWrap {
    recipient_id: String,
    recipient_pub_hex: String,
    ephemeral_pub_b64: String,
    nonce_b64: String,
    tag_b64: String,
    ciphertext_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct X25519WrappedDekEnvelope {
    version: u8,
    key_id: String,
    recipients: Vec<X25519RecipientWrap>,
}

/// Multi-recipient Zero-Knowledge E2EE key provider (`TierId = 0x02`).
///
/// Each DEK is wrapped individually for every active [`X25519Recipient`] using a fresh
/// ephemeral X25519 ECDH key exchange, HKDF-SHA256 key derivation, and AES-256-GCM.
pub struct X25519KeyProvider {
    local_identity: X25519Identity,
    recipients: RwLock<Vec<X25519Recipient>>,
    store: RwLock<KeyMetaStore>,
}

impl fmt::Debug for X25519KeyProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("X25519KeyProvider")
            .field("local_identity", &self.local_identity)
            .field(
                "recipient_count",
                &self.recipients.read().map(|r| r.len()).unwrap_or(0),
            )
            .finish()
    }
}

impl X25519KeyProvider {
    /// Creates a new multi-recipient provider for `local_identity` encrypting DEKs to `recipients`.
    pub fn new(
        local_identity: X25519Identity,
        recipients: Vec<X25519Recipient>,
    ) -> CoreResult<Self> {
        Self::from_key_metas(local_identity, recipients, Vec::new())
    }

    /// Reconstructs an [`X25519KeyProvider`] initialized with previously persisted/synced [`VaultKeyMeta`]s.
    pub fn from_key_metas(
        local_identity: X25519Identity,
        recipients: Vec<X25519Recipient>,
        initial_keys: Vec<VaultKeyMeta>,
    ) -> CoreResult<Self> {
        let deduped = dedup_recipients(recipients);
        if deduped.is_empty() {
            return Err(CoreError::Crypto(
                "X25519KeyProvider requires at least one recipient public key".to_string(),
            ));
        }
        let mut store = KeyMetaStore::default();
        store.import(initial_keys);
        Ok(Self {
            local_identity,
            recipients: RwLock::new(deduped),
            store: RwLock::new(store),
        })
    }

    /// Adds a recipient public key to the active recipient list (used for new & rotated DEKs).
    pub fn add_recipient(&self, recipient: X25519Recipient) {
        let mut guard = self.recipients.write().expect("recipients lock poisoned");
        if !guard.iter().any(|r| r.public_key == recipient.public_key) {
            guard.push(recipient);
        }
    }

    /// Removes a recipient by `recipient_id` from the active recipient list.
    /// Returns `true` if a matching recipient was removed.
    pub fn remove_recipient(&self, recipient_id: &str) -> bool {
        let mut guard = self.recipients.write().expect("recipients lock poisoned");
        let before = guard.len();
        guard.retain(|r| r.recipient_id != recipient_id);
        guard.len() != before
    }

    /// Removes a recipient by raw 32-byte X25519 public key.
    pub fn remove_recipient_by_pubkey(&self, pubkey: &[u8; 32]) -> bool {
        let mut guard = self.recipients.write().expect("recipients lock poisoned");
        let before = guard.len();
        guard.retain(|r| &r.public_key != pubkey);
        guard.len() != before
    }

    /// Replaces the active recipient set used for subsequent `active_dek` / `rotate_dek` calls.
    pub fn set_recipients(&self, recipients: Vec<X25519Recipient>) -> CoreResult<()> {
        let deduped = dedup_recipients(recipients);
        if deduped.is_empty() {
            return Err(CoreError::Crypto(
                "cannot set empty X25519 recipient list".to_string(),
            ));
        }
        *self.recipients.write().expect("recipients lock poisoned") = deduped;
        Ok(())
    }

    /// Returns a snapshot of the currently configured active recipients.
    pub fn recipients(&self) -> Vec<X25519Recipient> {
        self.recipients
            .read()
            .expect("recipients lock poisoned")
            .clone()
    }

    /// Exports all [`VaultKeyMeta`] records so other authorized recipients can sync and unwrap DEKs.
    pub fn export_key_metas(&self) -> Vec<VaultKeyMeta> {
        self.store.read().expect("store lock poisoned").export()
    }

    /// Imports synced [`VaultKeyMeta`] records from another device/member.
    pub fn import_key_metas(&self, metas: Vec<VaultKeyMeta>) {
        self.store
            .write()
            .expect("store lock poisoned")
            .import(metas);
    }

    /// Marks `key_id` as revoked locally.
    pub fn revoke_key(&self, key_id: &str) -> CoreResult<()> {
        self.store
            .write()
            .expect("store lock poisoned")
            .revoke(key_id)
    }

    fn provision_version(&self, scope: &KeyScope, version: u32) -> CoreResult<ActiveDek> {
        let recipients = self.recipients();
        if recipients.is_empty() {
            return Err(CoreError::Crypto(
                "cannot wrap X25519 DEK with empty recipient set".to_string(),
            ));
        }

        let key_id = format_versioned_key_id(scope, version);
        let dek = generate_random_dek();
        let mut wrapped_entries = Vec::with_capacity(recipients.len());
        let mut fingerprints = Vec::with_capacity(recipients.len());

        for recipient in &recipients {
            wrapped_entries.push(wrap_dek_for_x25519_recipient(&key_id, &dek, recipient)?);
            fingerprints.push(sha256_hex(&recipient.public_key)[..12].to_string());
        }
        fingerprints.sort();

        let envelope = X25519WrappedDekEnvelope {
            version: X25519_ENVELOPE_VERSION,
            key_id: key_id.clone(),
            recipients: wrapped_entries,
        };
        let env_json = serde_json::to_vec(&envelope)?;

        let meta = VaultKeyMeta {
            key_id: key_id.clone(),
            scope: scope.clone(),
            enc_tier: EncTier::E2eeX25519,
            wrapped_dek_b64: BASE64_STANDARD.encode(env_json),
            kek_ref: format!("x25519:{}", fingerprints.join(",")),
            status: VaultKeyStatus::Active,
            created_at: now_iso8601_utc(),
        };

        self.store
            .write()
            .expect("store lock poisoned")
            .record_new_active(scope, version, meta);

        Ok(ActiveDek {
            key_id,
            tier: EncTier::E2eeX25519,
            key: *dek,
        })
    }

    fn unwrap_meta(&self, meta: &VaultKeyMeta) -> CoreResult<[u8; DEK_LEN]> {
        if meta.enc_tier != EncTier::E2eeX25519 {
            return Err(CoreError::Crypto(format!(
                "key '{}' belongs to tier '{}', not e2ee_x25519",
                meta.key_id, meta.enc_tier
            )));
        }
        let env_bytes = BASE64_STANDARD
            .decode(&meta.wrapped_dek_b64)
            .map_err(|e| CoreError::Crypto(format!("invalid base64 X25519 DEK envelope: {e}")))?;
        let envelope: X25519WrappedDekEnvelope = serde_json::from_slice(&env_bytes)?;
        if envelope.version != X25519_ENVELOPE_VERSION {
            return Err(CoreError::Crypto(format!(
                "unsupported X25519 DEK envelope version: {}",
                envelope.version
            )));
        }
        if envelope.key_id != meta.key_id {
            return Err(CoreError::Crypto(format!(
                "X25519 envelope key_id mismatch: meta='{}', envelope='{}'",
                meta.key_id, envelope.key_id
            )));
        }

        let local_pub = self.local_identity.public_key();
        let local_pub_hex = hex::encode(local_pub);
        let entry = envelope
            .recipients
            .iter()
            .find(|r| r.recipient_pub_hex == local_pub_hex)
            .ok_or_else(|| {
                CoreError::Crypto(format!(
                    "X25519 recipient '{}' is not authorized to unwrap key '{}'",
                    self.local_identity.recipient_id, meta.key_id
                ))
            })?;

        unwrap_dek_for_x25519_identity(&meta.key_id, entry, &self.local_identity, &local_pub)
    }
}

#[async_trait::async_trait]
impl KeyProvider for X25519KeyProvider {
    async fn active_dek(&self, scope: &KeyScope) -> CoreResult<ActiveDek> {
        let existing = {
            let store = self.store.read().expect("store lock poisoned");
            if let Some(meta) = store.active_meta(scope) {
                Some(meta.clone())
            } else if store.has_any_for_scope(scope) {
                return Err(CoreError::Crypto(format!(
                    "no active X25519 DEK for scope '{}' (previous key was revoked; call rotate_dek)",
                    format_scope_prefix(scope)
                )));
            } else {
                None
            }
        };

        if let Some(meta) = existing {
            let key = self.unwrap_meta(&meta)?;
            return Ok(ActiveDek {
                key_id: meta.key_id,
                tier: EncTier::E2eeX25519,
                key,
            });
        }

        let version = self.store.read().expect("store lock poisoned").next_version(scope);
        self.provision_version(scope, version)
    }

    async fn resolve_dek(&self, key_id: &str) -> CoreResult<[u8; 32]> {
        let meta = self
            .store
            .read()
            .expect("store lock poisoned")
            .get_resolvable(key_id)?
            .clone();
        self.unwrap_meta(&meta)
    }

    async fn rotate_dek(&self, scope: &KeyScope) -> CoreResult<ActiveDek> {
        let next_ver = self
            .store
            .read()
            .expect("store lock poisoned")
            .next_version(scope);
        self.provision_version(scope, next_ver)
    }
}

fn dedup_recipients(recipients: Vec<X25519Recipient>) -> Vec<X25519Recipient> {
    let mut seen: HashSet<[u8; 32]> = HashSet::new();
    let mut out = Vec::with_capacity(recipients.len());
    for r in recipients {
        if seen.insert(r.public_key) {
            out.push(r);
        }
    }
    out
}

fn derive_x25519_wrap_key(
    shared_secret: &[u8; 32],
    ephemeral_pub: &[u8; 32],
    recipient_pub: &[u8; 32],
    key_id: &str,
) -> CoreResult<(Zeroizing<[u8; 32]>, Vec<u8>)> {
    let mut salt = [0u8; 64];
    salt[..32].copy_from_slice(ephemeral_pub);
    salt[32..].copy_from_slice(recipient_pub);

    let mut info = Vec::with_capacity(28 + key_id.len());
    info.extend_from_slice(b"huma:x25519-dek-wrap:v1\0");
    info.extend_from_slice(key_id.as_bytes());

    let hk = Hkdf::<Sha256>::new(Some(&salt), shared_secret);
    let mut wrap_key = Zeroizing::new([0u8; 32]);
    hk.expand(&info, &mut *wrap_key)
        .map_err(|e| CoreError::Crypto(format!("HKDF-SHA256 expand failed: {e}")))?;

    let mut aad = Vec::with_capacity(info.len() + 1 + 64);
    aad.extend_from_slice(&info);
    aad.push(0x00);
    aad.extend_from_slice(&salt);

    Ok((wrap_key, aad))
}

fn wrap_dek_for_x25519_recipient(
    key_id: &str,
    dek: &[u8; DEK_LEN],
    recipient: &X25519Recipient,
) -> CoreResult<X25519RecipientWrap> {
    let mut eph_raw = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(&mut *eph_raw);
    let eph_secret = StaticSecret::from(*eph_raw);
    let eph_pub = PublicKey::from(&eph_secret);
    let recipient_pk = PublicKey::from(recipient.public_key);

    let shared = eph_secret.diffie_hellman(&recipient_pk);
    if !shared.was_contributory() {
        return Err(CoreError::Crypto(format!(
            "non-contributory X25519 public key for recipient '{}'",
            recipient.recipient_id
        )));
    }

    let (wrap_key, aad) =
        derive_x25519_wrap_key(shared.as_bytes(), eph_pub.as_bytes(), &recipient.public_key, key_id)?;

    let mut nonce = [0u8; WRAP_NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);

    let mut buf = Zeroizing::new(dek.to_vec());
    let cipher = Aes256Gcm::new_from_slice(&*wrap_key)
        .map_err(|e| CoreError::Crypto(format!("AES-256-GCM init failed: {e}")))?;
    let tag = cipher
        .encrypt_in_place_detached(Nonce::from_slice(&nonce), &aad, &mut buf)
        .map_err(|_| CoreError::Crypto("X25519 recipient DEK wrap failed".to_string()))?;

    Ok(X25519RecipientWrap {
        recipient_id: recipient.recipient_id.clone(),
        recipient_pub_hex: recipient.public_key_hex(),
        ephemeral_pub_b64: BASE64_STANDARD.encode(eph_pub.as_bytes()),
        nonce_b64: BASE64_STANDARD.encode(nonce),
        tag_b64: BASE64_STANDARD.encode(tag.as_slice()),
        ciphertext_b64: BASE64_STANDARD.encode(&*buf),
    })
}

fn unwrap_dek_for_x25519_identity(
    key_id: &str,
    entry: &X25519RecipientWrap,
    identity: &X25519Identity,
    local_pub: &[u8; 32],
) -> CoreResult<[u8; DEK_LEN]> {
    let eph_bytes = BASE64_STANDARD
        .decode(&entry.ephemeral_pub_b64)
        .map_err(|e| CoreError::Crypto(format!("invalid ephemeral public key base64: {e}")))?;
    if eph_bytes.len() != 32 {
        return Err(CoreError::Crypto(format!(
            "invalid X25519 ephemeral public key length: expected 32, got {}",
            eph_bytes.len()
        )));
    }
    let mut eph_arr = [0u8; 32];
    eph_arr.copy_from_slice(&eph_bytes);
    let eph_pub = PublicKey::from(eph_arr);

    let nonce_bytes = BASE64_STANDARD
        .decode(&entry.nonce_b64)
        .map_err(|e| CoreError::Crypto(format!("invalid X25519 wrap nonce base64: {e}")))?;
    let tag_bytes = BASE64_STANDARD
        .decode(&entry.tag_b64)
        .map_err(|e| CoreError::Crypto(format!("invalid X25519 wrap tag base64: {e}")))?;
    let ct_bytes = BASE64_STANDARD
        .decode(&entry.ciphertext_b64)
        .map_err(|e| CoreError::Crypto(format!("invalid X25519 wrap ciphertext base64: {e}")))?;

    if nonce_bytes.len() != WRAP_NONCE_LEN
        || tag_bytes.len() != WRAP_TAG_LEN
        || ct_bytes.len() != DEK_LEN
    {
        return Err(CoreError::Crypto(
            "malformed X25519 wrapped DEK lengths".to_string(),
        ));
    }

    let local_secret = identity.static_secret();
    let shared = local_secret.diffie_hellman(&eph_pub);
    if !shared.was_contributory() {
        return Err(CoreError::Crypto(
            "non-contributory X25519 ephemeral public key".to_string(),
        ));
    }

    let (wrap_key, aad) =
        derive_x25519_wrap_key(shared.as_bytes(), &eph_arr, local_pub, key_id)?;

    let mut buf = Zeroizing::new(ct_bytes);
    let cipher = Aes256Gcm::new_from_slice(&*wrap_key)
        .map_err(|e| CoreError::Crypto(format!("AES-256-GCM init failed: {e}")))?;
    cipher
        .decrypt_in_place_detached(
            Nonce::from_slice(&nonce_bytes),
            &aad,
            &mut buf,
            Tag::from_slice(&tag_bytes),
        )
        .map_err(|_| {
            CoreError::Crypto(format!(
                "X25519 DEK unwrap authentication failed for recipient '{}' on key '{key_id}'",
                identity.recipient_id
            ))
        })?;

    let mut dek = [0u8; DEK_LEN];
    dek.copy_from_slice(&buf);
    Ok(dek)
}

// ---------------------------------------------------------------------------
// Tier 3 (0x03): EnterpriseKmsKeyProvider + Pluggable KmsBackend
// ---------------------------------------------------------------------------

/// Result of wrapping a 256-bit DEK via an external or mock KMS backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KmsWrapOutput {
    pub kek_ref: String,
    pub wrapped_dek: Vec<u8>,
}

/// Pluggable Enterprise KMS backend abstraction (AWS KMS, GCP KMS, HashiCorp Vault, or local mock).
#[async_trait::async_trait]
pub trait KmsBackend: Send + Sync {
    /// Wraps `plaintext_dek` under `kek_ref`, authenticating `context_aad` as KMS encryption context.
    async fn wrap_dek(
        &self,
        kek_ref: &str,
        plaintext_dek: &[u8; 32],
        context_aad: &[u8],
        principal: Option<&str>,
    ) -> CoreResult<KmsWrapOutput>;

    /// Unwraps `wrapped_dek` under `kek_ref` after enforcing KEK status & principal grant authorization.
    async fn unwrap_dek(
        &self,
        kek_ref: &str,
        wrapped_dek: &[u8],
        context_aad: &[u8],
        principal: Option<&str>,
    ) -> CoreResult<[u8; 32]>;
}

struct MockKmsKeyEntry {
    material: Zeroizing<[u8; 32]>,
    revoked: bool,
    /// When `Some`, only listed principals are allowed; when `None`, any non-revoked principal is allowed.
    allowed_principals: Option<HashSet<String>>,
    revoked_principals: HashSet<String>,
}

/// In-memory Enterprise KMS simulator supporting real AES-256-GCM wrapping,
/// KEK rotation, whole-KEK revocation, and per-principal offboarding revocation.
#[derive(Default)]
pub struct LocalMockKmsBackend {
    keys: RwLock<HashMap<String, MockKmsKeyEntry>>,
}

impl fmt::Debug for LocalMockKmsBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.keys.read().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("LocalMockKmsBackend")
            .field("kek_count", &count)
            .finish()
    }
}

impl LocalMockKmsBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// Convenience constructor that creates an initial active KEK under `kek_ref`.
    pub fn with_kek(kek_ref: impl Into<String>) -> Self {
        let backend = Self::new();
        let _ = backend.create_kek(kek_ref);
        backend
    }

    /// Provisions a new 256-bit master KEK under `kek_ref`.
    pub fn create_kek(&self, kek_ref: impl Into<String>) -> CoreResult<()> {
        let key_name = kek_ref.into();
        let mut guard = self.keys.write().expect("LocalMockKmsBackend lock poisoned");
        if guard.contains_key(&key_name) {
            return Err(CoreError::Conflict(format!(
                "KMS KEK '{key_name}' already exists"
            )));
        }
        let mut material = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(&mut *material);
        guard.insert(
            key_name,
            MockKmsKeyEntry {
                material,
                revoked: false,
                allowed_principals: None,
                revoked_principals: HashSet::new(),
            },
        );
        Ok(())
    }

    /// Revokes an entire KEK so all subsequent wrap/unwrap calls referencing it fail.
    pub fn revoke_kek(&self, kek_ref: &str) -> CoreResult<()> {
        let mut guard = self.keys.write().expect("LocalMockKmsBackend lock poisoned");
        let entry = guard.get_mut(kek_ref).ok_or_else(|| CoreError::NotFound {
            entity: "kms_kek",
            id: kek_ref.to_string(),
        })?;
        entry.revoked = true;
        Ok(())
    }

    /// Grants `principal` explicit access to `kek_ref` (enabling strict allowlist enforcement on this KEK).
    pub fn grant_principal(&self, kek_ref: &str, principal: impl Into<String>) -> CoreResult<()> {
        let mut guard = self.keys.write().expect("LocalMockKmsBackend lock poisoned");
        let entry = guard.get_mut(kek_ref).ok_or_else(|| CoreError::NotFound {
            entity: "kms_kek",
            id: kek_ref.to_string(),
        })?;
        let p = principal.into();
        entry.revoked_principals.remove(&p);
        entry
            .allowed_principals
            .get_or_insert_with(HashSet::new)
            .insert(p);
        Ok(())
    }

    /// Immediately revokes `principal`'s KMS grant on `kek_ref` (simulating employee offboarding).
    pub fn revoke_principal(&self, kek_ref: &str, principal: impl Into<String>) -> CoreResult<()> {
        let mut guard = self.keys.write().expect("LocalMockKmsBackend lock poisoned");
        let entry = guard.get_mut(kek_ref).ok_or_else(|| CoreError::NotFound {
            entity: "kms_kek",
            id: kek_ref.to_string(),
        })?;
        let p = principal.into();
        if let Some(allowed) = entry.allowed_principals.as_mut() {
            allowed.remove(&p);
        }
        entry.revoked_principals.insert(p);
        Ok(())
    }

    /// Returns `true` if `kek_ref` exists and has been revoked.
    pub fn is_kek_revoked(&self, kek_ref: &str) -> bool {
        self.keys
            .read()
            .expect("LocalMockKmsBackend lock poisoned")
            .get(kek_ref)
            .is_some_and(|e| e.revoked)
    }

    fn authorize<'a>(
        keys: &'a HashMap<String, MockKmsKeyEntry>,
        kek_ref: &str,
        principal: Option<&str>,
    ) -> CoreResult<&'a MockKmsKeyEntry> {
        let entry = keys.get(kek_ref).ok_or_else(|| {
            CoreError::Crypto(format!("KMS KEK '{kek_ref}' not found"))
        })?;
        if entry.revoked {
            return Err(CoreError::Crypto(format!(
                "KMS key authorization failed: KEK '{kek_ref}' has been revoked"
            )));
        }
        if let Some(p) = principal {
            if entry.revoked_principals.contains(p) {
                return Err(CoreError::Crypto(format!(
                    "KMS authorization denied: principal '{p}' grant is revoked for KEK '{kek_ref}'"
                )));
            }
            if let Some(allowed) = &entry.allowed_principals {
                if !allowed.contains(p) {
                    return Err(CoreError::Crypto(format!(
                        "KMS authorization denied: principal '{p}' lacks grant on KEK '{kek_ref}'"
                    )));
                }
            }
        } else if entry.allowed_principals.is_some() {
            return Err(CoreError::Crypto(format!(
                "KMS authorization denied: anonymous caller cannot access restricted KEK '{kek_ref}'"
            )));
        }
        Ok(entry)
    }
}

#[async_trait::async_trait]
impl KmsBackend for LocalMockKmsBackend {
    async fn wrap_dek(
        &self,
        kek_ref: &str,
        plaintext_dek: &[u8; 32],
        context_aad: &[u8],
        principal: Option<&str>,
    ) -> CoreResult<KmsWrapOutput> {
        let guard = self.keys.read().expect("LocalMockKmsBackend lock poisoned");
        let entry = Self::authorize(&guard, kek_ref, principal)?;
        let wrapped = aes_gcm_wrap_32(&entry.material, plaintext_dek, context_aad, KMS_MOCK_WRAP_VERSION)?;
        Ok(KmsWrapOutput {
            kek_ref: kek_ref.to_string(),
            wrapped_dek: wrapped,
        })
    }

    async fn unwrap_dek(
        &self,
        kek_ref: &str,
        wrapped_dek: &[u8],
        context_aad: &[u8],
        principal: Option<&str>,
    ) -> CoreResult<[u8; 32]> {
        let guard = self.keys.read().expect("LocalMockKmsBackend lock poisoned");
        let entry = Self::authorize(&guard, kek_ref, principal)?;
        aes_gcm_unwrap_32(
            &entry.material,
            wrapped_dek,
            context_aad,
            KMS_MOCK_WRAP_VERSION,
            "enterprise_kms",
        )
    }
}

/// Enterprise KMS key provider (`TierId = 0x03`, ADR-10).
///
/// Never caches plaintext DEKs across calls so KEK/principal revocations in the
/// underlying [`KmsBackend`] take effect immediately.
pub struct EnterpriseKmsKeyProvider {
    backend: Arc<dyn KmsBackend>,
    active_kek_ref: RwLock<String>,
    principal: Option<String>,
    store: Arc<RwLock<KeyMetaStore>>,
}

impl fmt::Debug for EnterpriseKmsKeyProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnterpriseKmsKeyProvider")
            .field(
                "active_kek_ref",
                &self.active_kek_ref.read().map(|s| s.clone()).unwrap_or_default(),
            )
            .field("principal", &self.principal)
            .finish()
    }
}

impl EnterpriseKmsKeyProvider {
    /// Creates a new Enterprise KMS provider backed by `backend` using `active_kek_ref`.
    pub fn new(
        backend: Arc<dyn KmsBackend>,
        active_kek_ref: impl Into<String>,
        principal: Option<String>,
    ) -> Self {
        Self {
            backend,
            active_kek_ref: RwLock::new(active_kek_ref.into()),
            principal,
            store: Arc::new(RwLock::new(KeyMetaStore::default())),
        }
    }

    /// Creates a view of this provider sharing the same KMS backend and vault key metadata store
    /// under a different authenticated enterprise `principal` (e.g., simulating another team member).
    pub fn for_principal(&self, principal: impl Into<String>) -> Self {
        let active_kek_ref = self
            .active_kek_ref
            .read()
            .expect("active_kek_ref lock poisoned")
            .clone();
        Self {
            backend: Arc::clone(&self.backend),
            active_kek_ref: RwLock::new(active_kek_ref),
            principal: Some(principal.into()),
            store: Arc::clone(&self.store),
        }
    }

    /// Updates the active KEK reference used for future `active_dek` / `rotate_dek` operations.
    pub fn set_active_kek_ref(&self, new_kek_ref: impl Into<String>) {
        *self
            .active_kek_ref
            .write()
            .expect("active_kek_ref lock poisoned") = new_kek_ref.into();
    }

    /// Returns the currently active KMS KEK reference.
    pub fn active_kek_ref(&self) -> String {
        self.active_kek_ref
            .read()
            .expect("active_kek_ref lock poisoned")
            .clone()
    }

    /// Exports all [`VaultKeyMeta`] records for persistence.
    pub fn export_key_metas(&self) -> Vec<VaultKeyMeta> {
        self.store.read().expect("store lock poisoned").export()
    }

    /// Imports persisted [`VaultKeyMeta`] records.
    pub fn import_key_metas(&self, metas: Vec<VaultKeyMeta>) {
        self.store
            .write()
            .expect("store lock poisoned")
            .import(metas);
    }

    /// Marks `key_id` as revoked in the vault key metadata store.
    pub fn revoke_key(&self, key_id: &str) -> CoreResult<()> {
        self.store
            .write()
            .expect("store lock poisoned")
            .revoke(key_id)
    }

    fn context_aad(key_id: &str, scope: &KeyScope) -> Vec<u8> {
        let scope_prefix = format_scope_prefix(scope);
        let mut aad = Vec::with_capacity(32 + key_id.len() + scope_prefix.len());
        aad.extend_from_slice(b"huma:dek-wrap:enterprise-kms:v1\0");
        aad.extend_from_slice(key_id.as_bytes());
        aad.push(0x00);
        aad.extend_from_slice(scope_prefix.as_bytes());
        aad
    }

    async fn provision_version(&self, scope: &KeyScope, version: u32) -> CoreResult<ActiveDek> {
        let key_id = format_versioned_key_id(scope, version);
        let dek = generate_random_dek();
        let kek_ref = self.active_kek_ref();
        let aad = Self::context_aad(&key_id, scope);

        let wrapped = self
            .backend
            .wrap_dek(&kek_ref, &dek, &aad, self.principal.as_deref())
            .await?;

        let meta = VaultKeyMeta {
            key_id: key_id.clone(),
            scope: scope.clone(),
            enc_tier: EncTier::EnterpriseKms,
            wrapped_dek_b64: BASE64_STANDARD.encode(&wrapped.wrapped_dek),
            kek_ref: wrapped.kek_ref,
            status: VaultKeyStatus::Active,
            created_at: now_iso8601_utc(),
        };

        self.store
            .write()
            .expect("store lock poisoned")
            .record_new_active(scope, version, meta);

        Ok(ActiveDek {
            key_id,
            tier: EncTier::EnterpriseKms,
            key: *dek,
        })
    }

    async fn unwrap_meta(&self, meta: &VaultKeyMeta) -> CoreResult<[u8; DEK_LEN]> {
        if meta.enc_tier != EncTier::EnterpriseKms {
            return Err(CoreError::Crypto(format!(
                "key '{}' belongs to tier '{}', not enterprise_kms",
                meta.key_id, meta.enc_tier
            )));
        }
        let wrapped = BASE64_STANDARD
            .decode(&meta.wrapped_dek_b64)
            .map_err(|e| CoreError::Crypto(format!("invalid base64 KMS wrapped DEK: {e}")))?;
        let aad = Self::context_aad(&meta.key_id, &meta.scope);
        self.backend
            .unwrap_dek(&meta.kek_ref, &wrapped, &aad, self.principal.as_deref())
            .await
    }
}

#[async_trait::async_trait]
impl KeyProvider for EnterpriseKmsKeyProvider {
    async fn active_dek(&self, scope: &KeyScope) -> CoreResult<ActiveDek> {
        let existing = {
            let store = self.store.read().expect("store lock poisoned");
            if let Some(meta) = store.active_meta(scope) {
                Some(meta.clone())
            } else if store.has_any_for_scope(scope) {
                return Err(CoreError::Crypto(format!(
                    "no active Enterprise KMS DEK for scope '{}' (previous key was revoked; call rotate_dek)",
                    format_scope_prefix(scope)
                )));
            } else {
                None
            }
        };

        if let Some(meta) = existing {
            let key = self.unwrap_meta(&meta).await?;
            return Ok(ActiveDek {
                key_id: meta.key_id,
                tier: EncTier::EnterpriseKms,
                key,
            });
        }

        let version = self.store.read().expect("store lock poisoned").next_version(scope);
        self.provision_version(scope, version).await
    }

    async fn resolve_dek(&self, key_id: &str) -> CoreResult<[u8; 32]> {
        let meta = self
            .store
            .read()
            .expect("store lock poisoned")
            .get_resolvable(key_id)?
            .clone();
        self.unwrap_meta(&meta).await
    }

    async fn rotate_dek(&self, scope: &KeyScope) -> CoreResult<ActiveDek> {
        let next_ver = self
            .store
            .read()
            .expect("store lock poisoned")
            .next_version(scope);
        self.provision_version(scope, next_ver).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ProjectId;

    #[test]
    fn key_id_formatting_and_version_parsing_round_trip() {
        let scope = KeyScope::Project(ProjectId::new("git-0123456789abcdef").unwrap());
        let id = format_versioned_key_id(&scope, 7);
        assert_eq!(id, "proj:git-0123456789abcdef:v7");
        assert_eq!(parse_key_version(&id), Some(7));
        assert_eq!(parse_key_version("invalid"), None);
    }

    #[test]
    fn argon2_kek_ref_round_trips() {
        let cfg = Argon2Config::fast_for_tests();
        let salt = [0xABu8; 16];
        let kek_ref = format_argon2_kek_ref(cfg, &salt);
        let (parsed_cfg, parsed_salt) = parse_argon2_kek_ref(&kek_ref).unwrap();
        assert_eq!(parsed_cfg, cfg);
        assert_eq!(parsed_salt, salt);
    }

    #[tokio::test]
    async fn revoked_passphrase_key_fails_resolution_until_rotated() {
        let provider =
            PassphraseKeyProvider::with_config("unit-test-pass", Argon2Config::fast_for_tests())
                .unwrap();
        let scope = KeyScope::Vault("primary".to_string());
        let v1 = provider.active_dek(&scope).await.unwrap();
        provider.revoke_key(&v1.key_id).unwrap();

        assert!(provider.resolve_dek(&v1.key_id).await.is_err());
        assert!(provider.active_dek(&scope).await.is_err());

        let v2 = provider.rotate_dek(&scope).await.unwrap();
        assert_eq!(v2.key_id, "vault:primary:v2");
        assert_eq!(provider.resolve_dek(&v2.key_id).await.unwrap(), v2.key);
    }
}
