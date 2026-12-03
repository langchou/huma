//! Dual-tier `HUMAENC2` envelope encryption & legacy `HUMAENC1`/`HUMACMP1` decoders (`PHASE1_SPEC.md` §4.3).
//!
//! Modules:
//! - [`envelope`]: `HUMAENC2` AES-256-GCM wire framing with full-header AAD and optional Zstd inner compression.
//! - [`providers`]: All three [`KeyProvider`] tiers — Argon2id passphrase E2EE (`0x01`),
//!   multi-recipient X25519 E2EE (`0x02`), and pluggable Enterprise KMS (`0x03`).
//! - [`legacy`]: Read-only byte-compatible decoders for v1 `HUMACMP1` and `HUMAENC1` frames.

pub mod envelope;
pub mod legacy;
pub mod providers;

pub use envelope::{
    decrypt_humaenc2, decrypt_humaenc2_with_key, encrypt_humaenc2, encrypt_humaenc2_with_level,
    has_humaenc2_magic, parse_humaenc2_header, HumaEnc2Compression, HumaEnc2Header,
    HUMAENC2_DEFAULT_ZSTD_LEVEL, HUMAENC2_FIXED_PREFIX_LEN, HUMAENC2_MAX_DECOMPRESSED_BYTES,
    HUMAENC2_NONCE_LEN, HUMAENC2_TAG_LEN,
};
pub use legacy::{
    decode_v1_payload, decompress_humacmp1, decrypt_humaenc1, has_humacmp1_magic,
    has_humaenc1_magic, inspect_v1_payload, verify_v1_manifest_key_hint, LegacyPayloadInspection,
    LegacySecret, HUMACMP1_ALGO_GZIP, HUMACMP1_ALGO_NONE, HUMACMP1_HEADER_LEN, HUMACMP1_MAGIC,
    HUMAENC1_AAD_LEN, HUMAENC1_AUTH_TAG_LEN, HUMAENC1_FRAME_VERIFIER_LEN, HUMAENC1_HEADER_LEN,
    HUMAENC1_IV_LEN, HUMAENC1_KDF_RAW_KEY, HUMAENC1_KDF_SCRYPT, HUMAENC1_MAGIC,
    HUMAENC1_MANIFEST_VERIFIER_LEN, HUMAENC1_SALT_LEN, HUMAENC1_VERSION_V1,
};
pub use providers::{
    format_scope_prefix, format_versioned_key_id, Argon2Config, EnterpriseKmsKeyProvider,
    KmsBackend, KmsWrapOutput, LocalMockKmsBackend, PassphraseKeyProvider, X25519Identity,
    X25519KeyProvider, X25519Recipient,
};

pub use crate::model::{EncTier, KeyScope, VaultKeyMeta, VaultKeyStatus};
pub use crate::traits::{
    ActiveDek, KeyProvider, HUMAENC2_CIPHER_AES_256_GCM, HUMAENC2_COMP_NONE, HUMAENC2_COMP_ZSTD,
    HUMAENC2_MAGIC, HUMAENC2_VERSION,
};
