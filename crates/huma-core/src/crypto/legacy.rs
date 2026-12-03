//! Read-only v1 wire decoders for `HUMACMP1` and `HUMAENC1` (`PHASE1_SPEC.md` §4.3).
//!
//! Maintained strictly byte-compatible with `packages/storage/src/crypto-codec.ts` so
//! `v1 -> v2` migration can transparently read legacy compressed, encrypted, and raw objects.
//!
//! Wire formats:
//! - `HUMACMP1`:
//!   - `[0..8)`  ASCII magic `"HUMACMP1"`
//!   - `[8]`     Algorithm ID (`0x00` = raw/store, `0x01` = gzip)
//!   - `[9..)`   Payload
//!
//! - `HUMAENC1`:
//!   - `[0..8)`   ASCII magic `"HUMAENC1"`
//!   - `[8]`      Format version (`0x01`)
//!   - `[9]`      KDF ID (`0x01` = scrypt N=16384/r=8/p=1, `0x02` = raw 32B key + HMAC-SHA256 subkey)
//!   - `[10..26)` 16B salt
//!   - `[26..34)` 8B key verifier `HMAC-SHA256(derivedKey, "huma-key-check")[0..8]`
//!   - `[34..46)` 12B AES-256-GCM IV (nonce)
//!   - `[46..62)` 16B AES-256-GCM auth tag (header `[0..46)` bound as AAD)
//!   - `[62..)`   AES-256-GCM ciphertext

use crate::error::{CoreError, CoreResult};
use aes_gcm::{
    aead::{AeadInPlace, KeyInit},
    Aes256Gcm, Nonce, Tag,
};
use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, STANDARD_NO_PAD as BASE64_NO_PAD};
use base64::Engine;
use flate2::read::GzDecoder;
use hmac::{Hmac, Mac};
use scrypt::{scrypt as scrypt_kdf, Params as ScryptParams};
use sha2::Sha256;
use std::io::Read;
use zeroize::Zeroizing;

type HmacSha256 = Hmac<Sha256>;

pub const HUMACMP1_MAGIC: &[u8; 8] = b"HUMACMP1";
pub const HUMAENC1_MAGIC: &[u8; 8] = b"HUMAENC1";

pub const HUMACMP1_ALGO_NONE: u8 = 0x00;
pub const HUMACMP1_ALGO_GZIP: u8 = 0x01;
pub const HUMACMP1_HEADER_LEN: usize = 9;

pub const HUMAENC1_VERSION_V1: u8 = 0x01;
pub const HUMAENC1_KDF_SCRYPT: u8 = 0x01;
pub const HUMAENC1_KDF_RAW_KEY: u8 = 0x02;

pub const HUMAENC1_SALT_LEN: usize = 16;
pub const HUMAENC1_FRAME_VERIFIER_LEN: usize = 8;
pub const HUMAENC1_MANIFEST_VERIFIER_LEN: usize = 16;
pub const HUMAENC1_IV_LEN: usize = 12;
pub const HUMAENC1_AUTH_TAG_LEN: usize = 16;
/// `[0..46)` authenticated header bound as AES-256-GCM AAD.
pub const HUMAENC1_AAD_LEN: usize =
    8 + 1 + 1 + HUMAENC1_SALT_LEN + HUMAENC1_FRAME_VERIFIER_LEN + HUMAENC1_IV_LEN; // 46
/// Total fixed header length including 16B auth tag (`62B`).
pub const HUMAENC1_HEADER_LEN: usize = HUMAENC1_AAD_LEN + HUMAENC1_AUTH_TAG_LEN; // 62

const KEY_CHECK_DOMAIN: &[u8] = b"huma-key-check";
const RAW_SUBKEY_DOMAIN: &[u8] = b"huma-aes256gcm-subkey-v1";

// Exact Node.js v1 scrypt parameters: N = 16384 (2^14), r = 8, p = 1.
const SCRYPT_LOG_N: u8 = 14;
const SCRYPT_R: u32 = 8;
const SCRYPT_P: u32 = 1;

/// Safety cap on decompressed legacy gzip payload size (512 MiB).
const LEGACY_MAX_DECOMPRESSED_BYTES: usize = 512 * 1024 * 1024;

/// Input secret for decrypting legacy v1 `HUMAENC1` frames.
#[derive(Clone, Copy)]
pub enum LegacySecret<'a> {
    /// Passphrase string OR encoded 32-byte key (`hex:<64hex>`, `base64:<b64>`, 64-char hex, or 44-char base64).
    Text(&'a str),
    /// Raw 32-byte symmetric master key (`HUMAENC1_KDF_RAW_KEY`).
    RawKey(&'a [u8; 32]),
    /// Raw byte slice that must be exactly 32 bytes (`HUMAENC1_KDF_RAW_KEY`).
    RawBytes(&'a [u8]),
}

impl<'a> From<&'a str> for LegacySecret<'a> {
    fn from(s: &'a str) -> Self {
        Self::Text(s)
    }
}

impl<'a> From<&'a [u8; 32]> for LegacySecret<'a> {
    fn from(k: &'a [u8; 32]) -> Self {
        Self::RawKey(k)
    }
}

/// Detected framing format of a legacy v1 storage payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyPayloadInspection {
    Encrypted { version: Option<u8>, kdf: Option<u8> },
    Compressed { algo: Option<u8> },
    Raw,
}

struct ParsedLegacySecret {
    kdf: u8,
    secret_bytes: Zeroizing<Vec<u8>>,
}

/// Returns `true` if `bytes` begins with the 8-byte `"HUMACMP1"` compression magic.
pub fn has_humacmp1_magic(bytes: &[u8]) -> bool {
    bytes.len() >= HUMACMP1_MAGIC.len() && &bytes[..8] == HUMACMP1_MAGIC
}

/// Returns `true` if `bytes` begins with the 8-byte `"HUMAENC1"` encryption magic.
pub fn has_humaenc1_magic(bytes: &[u8]) -> bool {
    bytes.len() >= HUMAENC1_MAGIC.len() && &bytes[..8] == HUMAENC1_MAGIC
}

/// Inspects the outer v1 framing without decrypting or decompressing.
pub fn inspect_v1_payload(bytes: &[u8]) -> LegacyPayloadInspection {
    if has_humaenc1_magic(bytes) {
        LegacyPayloadInspection::Encrypted {
            version: bytes.get(8).copied(),
            kdf: bytes.get(9).copied(),
        }
    } else if has_humacmp1_magic(bytes) {
        LegacyPayloadInspection::Compressed {
            algo: bytes.get(8).copied(),
        }
    } else {
        LegacyPayloadInspection::Raw
    }
}

/// Unwraps a v1 `HUMACMP1` compression frame (`0x00` raw or `0x01` gzip),
/// or returns `bytes` unchanged if unframed. Unwraps strictly once.
pub fn decompress_humacmp1(bytes: &[u8]) -> CoreResult<Vec<u8>> {
    if !has_humacmp1_magic(bytes) {
        return Ok(bytes.to_vec());
    }
    if bytes.len() < HUMACMP1_HEADER_LEN {
        return Err(CoreError::Crypto(
            "truncated HUMACMP1 compression header".to_string(),
        ));
    }

    let algo = bytes[8];
    let body = &bytes[HUMACMP1_HEADER_LEN..];
    match algo {
        HUMACMP1_ALGO_NONE => Ok(body.to_vec()),
        HUMACMP1_ALGO_GZIP => {
            let decoder = GzDecoder::new(body);
            let mut out = Vec::new();
            let limit = (LEGACY_MAX_DECOMPRESSED_BYTES as u64).saturating_add(1);
            decoder
                .take(limit)
                .read_to_end(&mut out)
                .map_err(|e| {
                    CoreError::Crypto(format!("failed to decompress HUMACMP1 gzip payload: {e}"))
                })?;
            if out.len() > LEGACY_MAX_DECOMPRESSED_BYTES {
                return Err(CoreError::Crypto(format!(
                    "HUMACMP1 decompressed payload exceeds limit ({LEGACY_MAX_DECOMPRESSED_BYTES} bytes)"
                )));
            }
            Ok(out)
        }
        other => Err(CoreError::Crypto(format!(
            "unsupported HUMACMP1 compression algorithm: 0x{other:02x}"
        ))),
    }
}

/// Decrypts a v1 `HUMAENC1` frame (read-only compatibility decoder),
/// or returns `bytes` unchanged if not `HUMAENC1`-framed.
pub fn decrypt_humaenc1(bytes: &[u8], secret: Option<LegacySecret<'_>>) -> CoreResult<Vec<u8>> {
    if !has_humaenc1_magic(bytes) {
        return Ok(bytes.to_vec());
    }

    let secret = secret.ok_or_else(|| {
        CoreError::Crypto(
            "missing encryption passphrase or key for legacy HUMAENC1 payload".to_string(),
        )
    })?;

    if bytes.len() < HUMAENC1_HEADER_LEN {
        return Err(CoreError::Crypto(format!(
            "truncated HUMAENC1 encryption frame: expected at least {HUMAENC1_HEADER_LEN} bytes, got {}",
            bytes.len()
        )));
    }

    let version = bytes[8];
    if version != HUMAENC1_VERSION_V1 {
        return Err(CoreError::Crypto(format!(
            "unsupported HUMAENC1 frame version: 0x{version:02x}"
        )));
    }

    let kdf = bytes[9];
    if kdf != HUMAENC1_KDF_SCRYPT && kdf != HUMAENC1_KDF_RAW_KEY {
        return Err(CoreError::Crypto(format!(
            "invalid or unsupported HUMAENC1 KDF id: 0x{kdf:02x}"
        )));
    }

    let parsed = parse_legacy_secret(secret)?;
    if parsed.kdf != kdf {
        return Err(CoreError::Crypto(
            "incorrect HUMAENC1 encryption passphrase or key (KDF mismatch)".to_string(),
        ));
    }

    let salt = &bytes[10..26];
    let frame_verifier = &bytes[26..34];
    let iv = &bytes[34..46];
    let auth_tag = &bytes[46..62];
    let ciphertext = &bytes[62..];
    let aad_header = &bytes[..HUMAENC1_AAD_LEN];

    let derived_key = derive_v1_key(&parsed, salt)?;
    let expected_verifier = compute_key_check_bytes(&derived_key, HUMAENC1_FRAME_VERIFIER_LEN)?;

    if !constant_time_eq(&expected_verifier, frame_verifier) {
        return Err(CoreError::Crypto(
            "incorrect HUMAENC1 encryption passphrase or key (key fingerprint mismatch)".to_string(),
        ));
    }

    let mut plain = ciphertext.to_vec();
    let cipher = Aes256Gcm::new_from_slice(&*derived_key)
        .map_err(|e| CoreError::Crypto(format!("failed to initialize AES-256-GCM: {e}")))?;
    cipher
        .decrypt_in_place_detached(
            Nonce::from_slice(iv),
            aad_header,
            &mut plain,
            Tag::from_slice(auth_tag),
        )
        .map_err(|_| {
            CoreError::Crypto(
                "HUMAENC1 AES-256-GCM authentication failed: payload was tampered with or corrupted"
                    .to_string(),
            )
        })?;

    Ok(plain)
}

/// Full v1 read-only storage payload decoder mirroring `decodeStoragePayload` in
/// `packages/storage/src/crypto-codec.ts`:
/// 1. If `HUMAENC1`-framed: authenticates and decrypts using `secret`.
/// 2. If (decrypted) payload is `HUMACMP1`-framed: decompresses gzip or unwraps raw `0x00`.
/// 3. Otherwise: transparently returns raw unframed bytes unchanged.
pub fn decode_v1_payload(bytes: &[u8], secret: Option<LegacySecret<'_>>) -> CoreResult<Vec<u8>> {
    if has_humaenc1_magic(bytes) {
        let decrypted = decrypt_humaenc1(bytes, secret)?;
        if has_humacmp1_magic(&decrypted) {
            decompress_humacmp1(&decrypted)
        } else {
            Ok(decrypted)
        }
    } else if has_humacmp1_magic(bytes) {
        decompress_humacmp1(bytes)
    } else {
        Ok(bytes.to_vec())
    }
}

/// Verifies whether `secret` matches a v1 `manifest.json` `keyHint`
/// (`v1:<kdfHex>:<saltHex>:<verifierHex>`), matching `verifyManifestKeyHint`.
pub fn verify_v1_manifest_key_hint(secret: LegacySecret<'_>, key_hint: &str) -> bool {
    let parts: Vec<&str> = key_hint.trim().split(':').collect();
    if parts.len() != 4 || parts[0] != "v1" {
        return false;
    }
    let Ok(expected_kdf) = u8::from_str_radix(parts[1], 16) else {
        return false;
    };
    if expected_kdf != HUMAENC1_KDF_SCRYPT && expected_kdf != HUMAENC1_KDF_RAW_KEY {
        return false;
    }
    if parts[2].len() != 32 || !parts[2].bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let Ok(salt) = hex::decode(parts[2]) else {
        return false;
    };
    if parts[3].is_empty() || !parts[3].bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let Ok(expected_verifier) = hex::decode(parts[3]) else {
        return false;
    };
    if expected_verifier.len() > 32 {
        return false;
    }

    let Ok(parsed) = parse_legacy_secret(secret) else {
        return false;
    };
    if parsed.kdf != expected_kdf {
        return false;
    }

    let Ok(derived) = derive_v1_key(&parsed, &salt) else {
        return false;
    };
    let Ok(actual_verifier) = compute_key_check_bytes(&derived, expected_verifier.len()) else {
        return false;
    };

    constant_time_eq(&actual_verifier, &expected_verifier)
}

fn parse_legacy_secret(secret: LegacySecret<'_>) -> CoreResult<ParsedLegacySecret> {
    match secret {
        LegacySecret::RawKey(key) => Ok(ParsedLegacySecret {
            kdf: HUMAENC1_KDF_RAW_KEY,
            secret_bytes: Zeroizing::new(key.to_vec()),
        }),
        LegacySecret::RawBytes(bytes) => {
            if bytes.len() != 32 {
                return Err(CoreError::Crypto(format!(
                    "invalid raw encryption key length: expected 32 bytes, got {}",
                    bytes.len()
                )));
            }
            Ok(ParsedLegacySecret {
                kdf: HUMAENC1_KDF_RAW_KEY,
                secret_bytes: Zeroizing::new(bytes.to_vec()),
            })
        }
        LegacySecret::Text(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(CoreError::Crypto(
                    "encryption passphrase or key cannot be empty".to_string(),
                ));
            }

            if let Some(rest) = trimmed.strip_prefix("hex:") {
                let hex_body = rest.trim();
                if hex_body.len() != 64 || !hex_body.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(CoreError::Crypto(
                        "invalid hex encryption key: expected 64 hex chars after 'hex:'"
                            .to_string(),
                    ));
                }
                let decoded = hex::decode(hex_body)
                    .map_err(|e| CoreError::Crypto(format!("invalid hex key: {e}")))?;
                return Ok(ParsedLegacySecret {
                    kdf: HUMAENC1_KDF_RAW_KEY,
                    secret_bytes: Zeroizing::new(decoded),
                });
            }

            if let Some(rest) = trimmed.strip_prefix("base64:") {
                let b64_body = rest.trim();
                let decoded = BASE64_STANDARD
                    .decode(b64_body)
                    .or_else(|_| BASE64_NO_PAD.decode(b64_body))
                    .map_err(|e| CoreError::Crypto(format!("invalid base64 key: {e}")))?;
                if decoded.len() != 32 {
                    return Err(CoreError::Crypto(format!(
                        "invalid base64 encryption key: expected 32 decoded bytes after 'base64:', got {}",
                        decoded.len()
                    )));
                }
                return Ok(ParsedLegacySecret {
                    kdf: HUMAENC1_KDF_RAW_KEY,
                    secret_bytes: Zeroizing::new(decoded),
                });
            }

            // Bare 64-character hex string -> 32-byte raw key.
            if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                let decoded = hex::decode(trimmed)
                    .map_err(|e| CoreError::Crypto(format!("invalid hex key: {e}")))?;
                return Ok(ParsedLegacySecret {
                    kdf: HUMAENC1_KDF_RAW_KEY,
                    secret_bytes: Zeroizing::new(decoded),
                });
            }

            // Canonical 44-character padded base64 encoding of a 32-byte raw key (`^[A-Za-z0-9+/]{43}=$`).
            if trimmed.len() == 44
                && trimmed.ends_with('=')
                && trimmed.as_bytes()[..43]
                    .iter()
                    .all(|&b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
            {
                if let Ok(decoded) = BASE64_STANDARD.decode(trimmed) {
                    if decoded.len() == 32 {
                        return Ok(ParsedLegacySecret {
                            kdf: HUMAENC1_KDF_RAW_KEY,
                            secret_bytes: Zeroizing::new(decoded),
                        });
                    }
                }
            }

            // Human passphrase -> scrypt KDF.
            Ok(ParsedLegacySecret {
                kdf: HUMAENC1_KDF_SCRYPT,
                secret_bytes: Zeroizing::new(trimmed.as_bytes().to_vec()),
            })
        }
    }
}

fn derive_v1_key(parsed: &ParsedLegacySecret, salt: &[u8]) -> CoreResult<Zeroizing<[u8; 32]>> {
    if salt.len() != HUMAENC1_SALT_LEN {
        return Err(CoreError::Crypto(format!(
            "invalid HUMAENC1 salt length: expected {HUMAENC1_SALT_LEN}, got {}",
            salt.len()
        )));
    }

    let mut key = Zeroizing::new([0u8; 32]);
    if parsed.kdf == HUMAENC1_KDF_RAW_KEY {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(&parsed.secret_bytes)
            .map_err(|e| CoreError::Crypto(format!("HMAC-SHA256 init failed: {e}")))?;
        mac.update(RAW_SUBKEY_DOMAIN);
        mac.update(salt);
        let digest = mac.finalize().into_bytes();
        key.copy_from_slice(&digest);
        return Ok(key);
    }

    let params = ScryptParams::new(SCRYPT_LOG_N, SCRYPT_R, SCRYPT_P, 32)
        .map_err(|e| CoreError::Crypto(format!("invalid scrypt params: {e}")))?;
    scrypt_kdf(&parsed.secret_bytes, salt, &params, &mut *key)
        .map_err(|e| CoreError::Crypto(format!("HUMAENC1 scrypt KDF failed: {e}")))?;
    Ok(key)
}

fn compute_key_check_bytes(derived_key: &[u8; 32], len: usize) -> CoreResult<Vec<u8>> {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(derived_key)
        .map_err(|e| CoreError::Crypto(format!("HMAC-SHA256 init failed: {e}")))?;
    mac.update(KEY_CHECK_DOMAIN);
    let digest = mac.finalize().into_bytes();
    Ok(digest[..len].to_vec())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_legacy_secret_matches_v1_classification_rules() {
        let raw_hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let raw_b64 = BASE64_STANDARD.encode([0x11u8; 32]);
        assert_eq!(raw_b64.len(), 44);

        assert_eq!(
            parse_legacy_secret(LegacySecret::Text(raw_hex)).unwrap().kdf,
            HUMAENC1_KDF_RAW_KEY
        );
        assert_eq!(
            parse_legacy_secret(LegacySecret::Text(&format!("hex:{raw_hex}")))
                .unwrap()
                .kdf,
            HUMAENC1_KDF_RAW_KEY
        );
        assert_eq!(
            parse_legacy_secret(LegacySecret::Text(&raw_b64))
                .unwrap()
                .kdf,
            HUMAENC1_KDF_RAW_KEY
        );
        assert_eq!(
            parse_legacy_secret(LegacySecret::Text(&format!("base64:{raw_b64}")))
                .unwrap()
                .kdf,
            HUMAENC1_KDF_RAW_KEY
        );
        assert_eq!(
            parse_legacy_secret(LegacySecret::Text("human passphrase"))
                .unwrap()
                .kdf,
            HUMAENC1_KDF_SCRYPT
        );
        assert!(parse_legacy_secret(LegacySecret::Text("   ")).is_err());
        assert!(parse_legacy_secret(LegacySecret::RawBytes(&[0u8; 16])).is_err());
    }

    #[test]
    fn decompress_humacmp1_rejects_truncated_and_unknown_algo() {
        assert!(decompress_humacmp1(b"HUMACMP1").is_err());
        assert!(decompress_humacmp1(b"HUMACMP1\x99abc").is_err());
        assert_eq!(decompress_humacmp1(b"HUMACMP1\x00raw").unwrap(), b"raw");
        assert_eq!(decompress_humacmp1(b"unframed").unwrap(), b"unframed");
    }
}
