//! Pure-Rust zero-external-dependency [`crate::ObjectStore`] implementations and factory.

pub mod factory;
pub mod gdrive;
pub mod local;
pub mod memory;
pub mod rclone;
pub mod s3;
pub mod webdav;

pub use factory::create_object_store;
pub use gdrive::{
    escape_drive_query_value, parse_gdrive_storage_quota, GoogleDriveConfig,
    GoogleDriveObjectStore, TokenRefreshCallback, GOOGLE_DRIVE_API_BASE_URL,
    GOOGLE_DRIVE_RESUMABLE_CHUNK_BYTES, GOOGLE_DRIVE_SIMPLE_UPLOAD_LIMIT_BYTES,
    GOOGLE_DRIVE_UPLOAD_BASE_URL, GOOGLE_OAUTH_TOKEN_URL,
};
pub use local::LocalObjectStore;
pub use memory::{InMemoryObjectStore, MemoryStoreMetrics};
pub use rclone::{
    extract_rclone_error, find_rclone_binary, parse_rclone_about_json, RcloneConfig,
    RcloneObjectStore,
};
pub use s3::{sign_aws_v4_request, S3Config, S3ObjectStore};
pub use webdav::{WebdavConfig, WebdavObjectStore};

use crate::{StorageError, StorageResult};
use chrono::{DateTime, Utc};
use rand::Rng;
use reqwest::StatusCode;
use std::time::Duration;

/// Validates and normalizes an object key for all [`crate::ObjectStore`] implementations.
///
/// Rejects empty keys, ASCII control characters, backslashes, and `.` / `..` path traversal
/// segments. Trims leading/trailing `/` and collapses empty segments cleanly.
pub fn normalize_object_key(key: &str) -> StorageResult<String> {
    if key.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(StorageError::InvalidConfig(format!(
            "object key '{key}' contains control characters"
        )));
    }
    if key.contains('\\') {
        return Err(StorageError::InvalidConfig(format!(
            "object key '{key}' cannot contain backslashes"
        )));
    }
    let trimmed = key.trim_matches('/');
    if trimmed.is_empty() {
        return Err(StorageError::InvalidConfig(
            "object key cannot be empty".to_string(),
        ));
    }

    let mut segments = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(StorageError::InvalidConfig(format!(
                "object key '{key}' contains invalid path segment '{seg}'"
            )));
        }
        segments.push(seg);
    }

    Ok(segments.join("/"))
}

/// Validates and normalizes a listing prefix (empty string means root; trailing `/` is preserved).
pub fn normalize_prefix(prefix: &str) -> StorageResult<String> {
    if prefix.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(StorageError::InvalidConfig(format!(
            "object prefix '{prefix}' contains control characters"
        )));
    }
    if prefix.contains('\\') {
        return Err(StorageError::InvalidConfig(format!(
            "object prefix '{prefix}' cannot contain backslashes"
        )));
    }
    let trimmed_start = prefix.trim_start_matches('/');
    if trimmed_start.is_empty() {
        return Ok(String::new());
    }
    let had_trailing_slash = trimmed_start.ends_with('/');
    let core = trimmed_start.trim_end_matches('/');
    if core.is_empty() {
        return Ok(String::new());
    }
    let mut segments = Vec::new();
    for seg in core.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(StorageError::InvalidConfig(format!(
                "object prefix '{prefix}' contains invalid segment '{seg}'"
            )));
        }
        segments.push(seg);
    }
    let mut out = segments.join("/");
    if had_trailing_slash {
        out.push('/');
    }
    Ok(out)
}

/// Builds a shared `reqwest::Client` configured with rustls native roots, sensible timeouts,
/// and automatic environment + OS system proxy resolution (always bypassing loopback).
pub(crate) fn build_http_client() -> StorageResult<reqwest::Client> {
    let builder = reqwest::Client::builder()
        .user_agent("huma-v2/2.0")
        .connect_timeout(Duration::from_secs(15))
        .pool_idle_timeout(Duration::from_secs(60));
    crate::proxy::apply_proxy_to_reqwest_builder(builder, None, false)
        .build()
        .map_err(|e| StorageError::Transport(format!("failed to build HTTP client: {e}")))
}

/// Safely slices `[offset .. offset + length)` from `bytes`, clamping the upper bound to
/// `bytes.len()` when `offset < bytes.len()` (matching HTTP `206 Partial Content` semantics).
pub(crate) fn slice_range_bytes(
    bytes: &[u8],
    offset: u64,
    length: u64,
) -> StorageResult<Vec<u8>> {
    let total = bytes.len() as u64;
    if length == 0 {
        if offset > total {
            return Err(StorageError::Transport(format!(
                "requested byte range offset {offset} exceeds object size {total}"
            )));
        }
        return Ok(Vec::new());
    }
    if offset >= total {
        return Err(StorageError::Transport(format!(
            "requested byte range [{offset}..+{length}) out of bounds for object size {total}"
        )));
    }
    let start = usize::try_from(offset).map_err(|_| {
        StorageError::Transport(format!("range offset {offset} exceeds platform usize"))
    })?;
    let end_u64 = offset.saturating_add(length).min(total);
    let end = usize::try_from(end_u64).map_err(|_| {
        StorageError::Transport(format!("range end {end_u64} exceeds platform usize"))
    })?;
    Ok(bytes[start..end].to_vec())
}

/// Formats an inclusive HTTP `Range: bytes={offset}-{end}` header value for `length > 0`.
pub(crate) fn format_http_range_header(offset: u64, length: u64) -> StorageResult<String> {
    if length == 0 {
        return Err(StorageError::InvalidConfig(
            "HTTP Range header requires length > 0".to_string(),
        ));
    }
    let end = offset.checked_add(length - 1).ok_or_else(|| {
        StorageError::Transport("byte range offset + length overflow".to_string())
    })?;
    Ok(format!("bytes={offset}-{end}"))
}

/// Returns `true` for HTTP statuses eligible for transient exponential-backoff retry.
pub(crate) fn is_transient_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS
            | StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    )
}

/// Parses an HTTP `Retry-After` header (integer/float seconds or RFC 2822 HTTP-date).
pub(crate) fn parse_retry_after_ms(header_val: Option<&str>) -> Option<u64> {
    let trimmed = header_val?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(secs) = trimmed.parse::<f64>() {
        if secs.is_finite() && secs >= 0.0 {
            return Some((secs * 1000.0).round() as u64);
        }
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        let now = Utc::now();
        let diff_ms = dt.with_timezone(&Utc).signed_duration_since(now).num_milliseconds();
        return Some(diff_ms.max(0) as u64);
    }
    None
}

/// Computes bounded exponential backoff delay with jitter, honoring `Retry-After` when supplied.
pub(crate) fn compute_retry_delay(
    attempt: usize,
    base_delay_ms: u64,
    retry_after_header: Option<&str>,
) -> Duration {
    if let Some(ra_ms) = parse_retry_after_ms(retry_after_header) {
        return Duration::from_millis(ra_ms.min(30_000));
    }
    if base_delay_ms == 0 {
        return Duration::from_millis(0);
    }
    let exp = 1u64.checked_shl(attempt.min(10) as u32).unwrap_or(1024);
    let base = base_delay_ms.saturating_mul(exp);
    let jitter = rand::thread_rng().gen_range(0..=base_delay_ms.max(1));
    Duration::from_millis(base.saturating_add(jitter).min(30_000))
}

/// Sanitizes remote error response snippets for safe diagnostics (no ANSI/control chars).
pub(crate) fn sanitize_error_snippet(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(300));
    let mut prev_space = false;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space && !cleaned.is_empty() {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            cleaned.push(ch);
            prev_space = false;
        }
        if cleaned.len() >= 300 {
            break;
        }
    }
    cleaned.trim().to_string()
}

/// Unescapes standard XML entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`, `&#...;`, `&#x...;`).
pub(crate) fn unescape_xml_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        rest = &rest[amp_idx + 1..];
        if let Some(semi_idx) = rest.find(';') {
            let entity = &rest[..semi_idx];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &rest[semi_idx + 1..];
            } else {
                out.push('&');
            }
        } else {
            out.push('&');
            break;
        }
    }
    out.push_str(rest);
    out
}

/// Percent-decodes UTF-8 URL path segments (preserving invalid sequences lossily).
pub(crate) fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
