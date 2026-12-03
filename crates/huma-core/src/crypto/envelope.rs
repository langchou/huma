//! `HUMAENC2` dual-tier authenticated envelope encryption framing (`PHASE1_SPEC.md` §4.3).
//!
//! Wire layout:
//! ```text
//! [0..8)      Magic "HUMAENC2" (8B)
//! [8]         FormatVersion = 0x02 (1B)
//! [9]         TierId (1B): 0x01 = E2EE Passphrase, 0x02 = E2EE X25519, 0x03 = Enterprise KMS
//! [10]        CipherId = 0x01 (AES-256-GCM) (1B)
//! [11]        CompressionInner = 0x00 (None) | 0x01 (Zstd) (1B)
//! [12..14)    KeyIdLen: u16 big-endian (2B)
//! [14..14+K)  KeyId UTF-8 bytes
//! [..+12)     12B random AES-256-GCM Nonce
//! [..+16)     16B AES-256-GCM Auth Tag (header [0..TagStart) bound as AAD)
//! [..EOF)     AES-256-GCM Ciphertext
//! ```

use crate::error::{CoreError, CoreResult};
use crate::model::EncTier;
use crate::traits::{
    ActiveDek, KeyProvider, HUMAENC2_CIPHER_AES_256_GCM, HUMAENC2_COMP_NONE, HUMAENC2_COMP_ZSTD,
    HUMAENC2_MAGIC, HUMAENC2_VERSION,
};
use aes_gcm::{
    aead::{AeadInPlace, KeyInit},
    Aes256Gcm, Nonce, Tag,
};
use rand::rngs::OsRng;
use rand::RngCore;
use std::io::{Cursor, Read};
use zeroize::Zeroizing;

/// Fixed prefix length before variable-length `KeyId`:
/// `8B magic + 1B version + 1B tier + 1B cipher + 1B compression + 2B key_id_len = 14B`.
pub const HUMAENC2_FIXED_PREFIX_LEN: usize = 14;
/// AES-256-GCM nonce length in bytes.
pub const HUMAENC2_NONCE_LEN: usize = 12;
/// AES-256-GCM authentication tag length in bytes.
pub const HUMAENC2_TAG_LEN: usize = 16;
/// Default Zstd compression level (`PHASE1_SPEC.md` §1.3).
pub const HUMAENC2_DEFAULT_ZSTD_LEVEL: i32 = 3;
/// Hard safety limit on decompressed frame payload size (512 MiB) to guard against zip bombs.
pub const HUMAENC2_MAX_DECOMPRESSED_BYTES: usize = 512 * 1024 * 1024;

/// Inner compression codec carried inside a `HUMAENC2` frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HumaEnc2Compression {
    None,
    Zstd,
}

impl HumaEnc2Compression {
    pub const fn wire_id(self) -> u8 {
        match self {
            Self::None => HUMAENC2_COMP_NONE,
            Self::Zstd => HUMAENC2_COMP_ZSTD,
        }
    }

    pub fn from_wire_id(id: u8) -> CoreResult<Self> {
        match id {
            HUMAENC2_COMP_NONE => Ok(Self::None),
            HUMAENC2_COMP_ZSTD => Ok(Self::Zstd),
            other => Err(CoreError::Crypto(format!(
                "unknown HUMAENC2 CompressionInner id: 0x{other:02x}"
            ))),
        }
    }
}

/// Zero-decrypt parsed metadata from a `HUMAENC2` frame header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumaEnc2Header {
    pub version: u8,
    pub tier: EncTier,
    pub cipher_id: u8,
    pub compression: HumaEnc2Compression,
    pub key_id: String,
    pub nonce: [u8; HUMAENC2_NONCE_LEN],
    /// Exact byte offset where the 16-byte AES-GCM authentication tag begins.
    /// The entire slice `[0..header_len)` is bound as AES-256-GCM AAD.
    pub header_len: usize,
}

impl HumaEnc2Header {
    /// Byte offset where the AES-256-GCM ciphertext begins (`header_len + 16`).
    pub const fn ciphertext_offset(&self) -> usize {
        self.header_len + HUMAENC2_TAG_LEN
    }
}

/// Fast check for the 8-byte `"HUMAENC2"` wire magic prefix.
pub fn has_humaenc2_magic(bytes: &[u8]) -> bool {
    bytes.len() >= HUMAENC2_MAGIC.len() && &bytes[..HUMAENC2_MAGIC.len()] == HUMAENC2_MAGIC
}

/// Parses and validates a `HUMAENC2` header without decrypting the payload.
///
/// Useful for routing `key_id` resolution, inspecting encryption tier, or checking
/// compression mode before fetching a DEK.
pub fn parse_humaenc2_header(frame: &[u8]) -> CoreResult<HumaEnc2Header> {
    if frame.len() < HUMAENC2_FIXED_PREFIX_LEN {
        return Err(CoreError::Crypto(format!(
            "truncated HUMAENC2 frame: expected at least {HUMAENC2_FIXED_PREFIX_LEN} header bytes, got {}",
            frame.len()
        )));
    }
    if &frame[..8] != HUMAENC2_MAGIC {
        return Err(CoreError::Crypto(
            "invalid HUMAENC2 magic header".to_string(),
        ));
    }

    let version = frame[8];
    if version != HUMAENC2_VERSION {
        return Err(CoreError::Crypto(format!(
            "unsupported HUMAENC2 format version: 0x{version:02x}"
        )));
    }

    let tier = EncTier::from_wire_tier_id(frame[9])?;

    let cipher_id = frame[10];
    if cipher_id != HUMAENC2_CIPHER_AES_256_GCM {
        return Err(CoreError::Crypto(format!(
            "unsupported HUMAENC2 CipherId: 0x{cipher_id:02x}"
        )));
    }

    let compression = HumaEnc2Compression::from_wire_id(frame[11])?;

    let key_id_len = u16::from_be_bytes([frame[12], frame[13]]) as usize;
    if key_id_len == 0 {
        return Err(CoreError::Crypto(
            "HUMAENC2 KeyId length cannot be zero".to_string(),
        ));
    }

    let key_id_end = HUMAENC2_FIXED_PREFIX_LEN + key_id_len;
    let header_len = key_id_end + HUMAENC2_NONCE_LEN;
    let min_frame_len = header_len + HUMAENC2_TAG_LEN;
    if frame.len() < min_frame_len {
        return Err(CoreError::Crypto(format!(
            "truncated HUMAENC2 frame: expected at least {min_frame_len} bytes for header+tag, got {}",
            frame.len()
        )));
    }

    let key_id = std::str::from_utf8(&frame[HUMAENC2_FIXED_PREFIX_LEN..key_id_end])
        .map_err(|e| CoreError::Crypto(format!("invalid UTF-8 in HUMAENC2 KeyId: {e}")))?
        .to_string();

    let mut nonce = [0u8; HUMAENC2_NONCE_LEN];
    nonce.copy_from_slice(&frame[key_id_end..header_len]);

    Ok(HumaEnc2Header {
        version,
        tier,
        cipher_id,
        compression,
        key_id,
        nonce,
        header_len,
    })
}

/// Encrypts `plaintext` into a `HUMAENC2` authenticated frame using AES-256-GCM and optional Zstd compression.
///
/// The entire header `[0..tag_start)` (magic, version, tier, cipher, compression, key_id_len,
/// key_id, nonce) is passed as AAD so tampering with any header byte causes authentication failure.
pub fn encrypt_humaenc2(
    plaintext: &[u8],
    dek: &ActiveDek,
    compress_zstd: bool,
) -> CoreResult<Vec<u8>> {
    encrypt_humaenc2_with_level(plaintext, dek, compress_zstd, HUMAENC2_DEFAULT_ZSTD_LEVEL)
}

/// Same as [`encrypt_humaenc2`] with an explicit Zstd compression level (e.g., `9` for epoch compaction).
pub fn encrypt_humaenc2_with_level(
    plaintext: &[u8],
    dek: &ActiveDek,
    compress_zstd: bool,
    zstd_level: i32,
) -> CoreResult<Vec<u8>> {
    let key_id_bytes = dek.key_id.as_bytes();
    if key_id_bytes.is_empty() {
        return Err(CoreError::Crypto(
            "cannot encrypt HUMAENC2 frame with empty key_id".to_string(),
        ));
    }
    let key_id_len = u16::try_from(key_id_bytes.len()).map_err(|_| {
        CoreError::Crypto(format!(
            "HUMAENC2 key_id length {} exceeds u16::MAX",
            key_id_bytes.len()
        ))
    })?;

    let compression = if compress_zstd {
        HumaEnc2Compression::Zstd
    } else {
        HumaEnc2Compression::None
    };

    let mut payload_buf = Zeroizing::new(if compress_zstd {
        zstd::stream::encode_all(Cursor::new(plaintext), zstd_level)
            .map_err(|e| CoreError::Crypto(format!("HUMAENC2 Zstd compression failed: {e}")))?
    } else {
        plaintext.to_vec()
    });

    let mut nonce = [0u8; HUMAENC2_NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);

    let header_len = HUMAENC2_FIXED_PREFIX_LEN + key_id_bytes.len() + HUMAENC2_NONCE_LEN;
    let mut frame = Vec::with_capacity(header_len + HUMAENC2_TAG_LEN + payload_buf.len());
    frame.extend_from_slice(HUMAENC2_MAGIC);
    frame.push(HUMAENC2_VERSION);
    frame.push(dek.tier.wire_tier_id());
    frame.push(HUMAENC2_CIPHER_AES_256_GCM);
    frame.push(compression.wire_id());
    frame.extend_from_slice(&key_id_len.to_be_bytes());
    frame.extend_from_slice(key_id_bytes);
    frame.extend_from_slice(&nonce);
    debug_assert_eq!(frame.len(), header_len);

    let cipher = Aes256Gcm::new_from_slice(&dek.key)
        .map_err(|e| CoreError::Crypto(format!("failed to initialize AES-256-GCM: {e}")))?;

    let tag = cipher
        .encrypt_in_place_detached(Nonce::from_slice(&nonce), &frame[..header_len], &mut payload_buf)
        .map_err(|_| CoreError::Crypto("AES-256-GCM encryption failed".to_string()))?;

    frame.extend_from_slice(tag.as_slice());
    frame.extend_from_slice(&payload_buf);
    Ok(frame)
}

/// Synchronously decrypts and verifies a `HUMAENC2` frame given a pre-resolved 32-byte DEK.
pub fn decrypt_humaenc2_with_key(frame: &[u8], dek: &[u8; 32]) -> CoreResult<Vec<u8>> {
    let header = parse_humaenc2_header(frame)?;
    let aad = &frame[..header.header_len];
    let tag_start = header.header_len;
    let ciphertext_start = header.ciphertext_offset();
    let tag = Tag::from_slice(&frame[tag_start..ciphertext_start]);

    let mut buf = Zeroizing::new(frame[ciphertext_start..].to_vec());
    let cipher = Aes256Gcm::new_from_slice(dek)
        .map_err(|e| CoreError::Crypto(format!("failed to initialize AES-256-GCM: {e}")))?;

    cipher
        .decrypt_in_place_detached(Nonce::from_slice(&header.nonce), aad, &mut buf, tag)
        .map_err(|_| {
            CoreError::Crypto(format!(
                "HUMAENC2 AES-256-GCM authentication failed for key_id '{}': header, tag, or ciphertext was tampered with or key is incorrect",
                header.key_id
            ))
        })?;

    match header.compression {
        HumaEnc2Compression::None => Ok(buf.to_vec()),
        HumaEnc2Compression::Zstd => decompress_zstd_bounded(&buf),
    }
}

/// Decrypts a `HUMAENC2` frame by resolving its `key_id` through `provider`.
pub async fn decrypt_humaenc2(
    frame: &[u8],
    provider: &dyn KeyProvider,
) -> CoreResult<Vec<u8>> {
    let header = parse_humaenc2_header(frame)?;
    let dek = Zeroizing::new(provider.resolve_dek(&header.key_id).await?);
    decrypt_humaenc2_with_key(frame, &dek)
}

fn decompress_zstd_bounded(compressed: &[u8]) -> CoreResult<Vec<u8>> {
    let decoder = zstd::stream::read::Decoder::new(Cursor::new(compressed))
        .map_err(|e| CoreError::Crypto(format!("failed to open HUMAENC2 Zstd stream: {e}")))?;
    let mut out = Vec::new();
    let limit = (HUMAENC2_MAX_DECOMPRESSED_BYTES as u64).saturating_add(1);
    decoder
        .take(limit)
        .read_to_end(&mut out)
        .map_err(|e| CoreError::Crypto(format!("HUMAENC2 Zstd decompression failed: {e}")))?;
    if out.len() > HUMAENC2_MAX_DECOMPRESSED_BYTES {
        return Err(CoreError::Crypto(format!(
            "HUMAENC2 decompressed payload exceeds maximum allowed size ({HUMAENC2_MAX_DECOMPRESSED_BYTES} bytes)"
        )));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_dek(tier: EncTier) -> ActiveDek {
        ActiveDek {
            key_id: "proj:git-0123456789abcdef:v1".to_string(),
            tier,
            key: [0x42u8; 32],
        }
    }

    #[test]
    fn encrypt_produces_unique_nonces_and_compresses_repetitive_payload() {
        let dek = sample_dek(EncTier::E2eePassphrase);
        let plain = b"repetitive json turn payload block ".repeat(500);
        let f1 = encrypt_humaenc2(&plain, &dek, true).unwrap();
        let f2 = encrypt_humaenc2(&plain, &dek, true).unwrap();

        let h1 = parse_humaenc2_header(&f1).unwrap();
        let h2 = parse_humaenc2_header(&f2).unwrap();
        assert_ne!(h1.nonce, h2.nonce);
        assert_eq!(h1.compression, HumaEnc2Compression::Zstd);
        assert!(f1.len() < plain.len() / 10);
        assert_eq!(decrypt_humaenc2_with_key(&f1, &dek.key).unwrap(), plain);
        assert_eq!(decrypt_humaenc2_with_key(&f2, &dek.key).unwrap(), plain);
    }

    #[test]
    fn rejects_empty_key_id_and_wrong_dek() {
        let bad_dek = ActiveDek {
            key_id: String::new(),
            tier: EncTier::EnterpriseKms,
            key: [0x11u8; 32],
        };
        assert!(encrypt_humaenc2(b"hello", &bad_dek, false).is_err());

        let good_dek = sample_dek(EncTier::EnterpriseKms);
        let frame = encrypt_humaenc2(b"secret", &good_dek, false).unwrap();
        let wrong_key = [0x99u8; 32];
        assert!(decrypt_humaenc2_with_key(&frame, &wrong_key).is_err());
    }
}
