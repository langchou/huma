//! Remote URL parsing, sanitization, and typed credential/configuration structs
//! for all Huma v2 storage schemes.

use crate::{RemoteKind, StorageError, StorageResult};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;
use url::Url;

/// Specific S3-compatible provider flavor parsed from a remote URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum S3Provider {
    AwsS3,
    CloudflareR2,
    AliyunOss,
}

impl S3Provider {
    pub const fn remote_kind(self) -> RemoteKind {
        match self {
            Self::AwsS3 => RemoteKind::S3,
            Self::CloudflareR2 => RemoteKind::CfR2,
            Self::AliyunOss => RemoteKind::Oss,
        }
    }

    pub const fn default_scheme(self) -> &'static str {
        match self {
            Self::AwsS3 => "s3",
            Self::CloudflareR2 => "r2",
            Self::AliyunOss => "oss",
        }
    }
}

/// Google Drive storage space targeted by a `gdrive://` URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GdriveSpace {
    Drive,
    AppDataFolder,
}

impl GdriveSpace {
    pub const fn as_api_space(self) -> &'static str {
        match self {
            Self::Drive => "drive",
            Self::AppDataFolder => "appDataFolder",
        }
    }
}

/// Normalized, parsed representation of a Huma v2 remote URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedRemoteUrl {
    S3 {
        provider: S3Provider,
        raw_url: String,
        sanitized_url: String,
        bucket: String,
        prefix: String,
        endpoint: Option<String>,
        region: Option<String>,
        account_id: Option<String>,
        path_style: Option<bool>,
    },
    WebDav {
        raw_url: String,
        sanitized_url: String,
        http_base_url: String,
        username: Option<String>,
        password: Option<String>,
    },
    GDrive {
        raw_url: String,
        sanitized_url: String,
        space: GdriveSpace,
        folder_path: String,
        root_folder_id: Option<String>,
    },
    Local {
        raw_url: String,
        sanitized_url: String,
        local_path: PathBuf,
    },
    Rclone {
        raw_url: String,
        sanitized_url: String,
        remote_name: String,
        remote_path: String,
    },
    HumaServer {
        raw_url: String,
        sanitized_url: String,
        base_url: String,
    },
}

impl ParsedRemoteUrl {
    pub fn kind(&self) -> RemoteKind {
        match self {
            Self::S3 { provider, .. } => provider.remote_kind(),
            Self::WebDav { .. } => RemoteKind::WebDav,
            Self::GDrive { .. } => RemoteKind::GDrive,
            Self::Local { .. } => RemoteKind::Local,
            Self::Rclone { .. } => RemoteKind::Rclone,
            Self::HumaServer { .. } => RemoteKind::HumaServer,
        }
    }

    pub fn raw_url(&self) -> &str {
        match self {
            Self::S3 { raw_url, .. }
            | Self::WebDav { raw_url, .. }
            | Self::GDrive { raw_url, .. }
            | Self::Local { raw_url, .. }
            | Self::Rclone { raw_url, .. }
            | Self::HumaServer { raw_url, .. } => raw_url,
        }
    }

    pub fn sanitized_url(&self) -> &str {
        match self {
            Self::S3 { sanitized_url, .. }
            | Self::WebDav { sanitized_url, .. }
            | Self::GDrive { sanitized_url, .. }
            | Self::Local { sanitized_url, .. }
            | Self::Rclone { sanitized_url, .. }
            | Self::HumaServer { sanitized_url, .. } => sanitized_url,
        }
    }
}

/// Remote endpoint configuration passed to [`crate::stores::create_object_store`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteConfig {
    pub name: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_style: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rclone_bin: Option<String>,
}

impl RemoteConfig {
    pub fn new(name: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            url: url.into(),
            endpoint: None,
            region: None,
            account_id: None,
            path_style: None,
            rclone_bin: None,
        }
    }
}

/// S3 / Cloudflare R2 / Aliyun OSS / MinIO credentials.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct S3Credentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

impl fmt::Debug for S3Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Credentials")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("account_id", &self.account_id)
            .finish()
    }
}

/// WebDAV Basic or Bearer credentials.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebDavCredentials {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<String>,
}

impl fmt::Debug for WebDavCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebDavCredentials")
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Google Drive OAuth 2.0 credentials.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GDriveCredentials {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_token_expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upload_base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_url: Option<String>,
}

impl fmt::Debug for GDriveCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GDriveCredentials")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "access_token",
                &self.access_token.as_ref().map(|_| "<redacted>"),
            )
            .field("access_token_expires_at", &self.access_token_expires_at)
            .field("account_email", &self.account_email)
            .finish()
    }
}

/// Mode B `huma-server` bearer credentials.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HumaServerCredentials {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<String>,
}

impl fmt::Debug for HumaServerCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HumaServerCredentials")
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Unified credentials container passed to [`crate::stores::create_object_store`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RemoteCredentials {
    #[default]
    None,
    S3(S3Credentials),
    WebDav(WebDavCredentials),
    GDrive(GDriveCredentials),
    HumaServer(HumaServerCredentials),
}

// ---------------------------------------------------------------------------
// URL Parsing Implementation
// ---------------------------------------------------------------------------

fn contains_control_chars(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f)
}

fn percent_decode_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn validate_relative_segments(raw_url: &str, path: &str) -> StorageResult<String> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let mut clean_segments = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() {
            return Err(StorageError::InvalidConfig(format!(
                "invalid remote URL '{raw_url}': empty path segment"
            )));
        }
        let decoded = percent_decode_lossy(seg);
        if seg == "."
            || seg == ".."
            || decoded == "."
            || decoded == ".."
            || decoded.contains('/')
            || decoded.contains('\\')
            || contains_control_chars(&decoded)
        {
            return Err(StorageError::InvalidConfig(format!(
                "invalid remote URL '{raw_url}': unsafe path segment '{seg}'"
            )));
        }
        clean_segments.push(seg);
    }
    Ok(clean_segments.join("/"))
}

fn parse_bool_param(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => Some(true),
        "0" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn expand_tilde_path(raw: &str) -> PathBuf {
    if raw == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    } else if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}

fn parse_s3_like_url(
    raw_url: &str,
    scheme_prefix: &str,
    provider: S3Provider,
    canonical_scheme: &str,
) -> StorageResult<ParsedRemoteUrl> {
    let after = &raw_url[scheme_prefix.len()..];
    if after.is_empty() || after.starts_with('/') {
        return Err(StorageError::InvalidConfig(format!(
            "invalid {canonical_scheme} URL '{raw_url}': missing bucket name"
        )));
    }

    // Validate raw path segments BEFORE `Url::parse` normalizes away `.` / `..`!
    let without_query = after.split(['?', '#']).next().unwrap_or(after);
    if let Some((_, raw_path)) = without_query.split_once('/') {
        let _ = validate_relative_segments(raw_url, raw_path)?;
    }

    let http_equiv = format!("https://{after}");
    let parsed = Url::parse(&http_equiv).map_err(|e| {
        StorageError::InvalidConfig(format!("invalid {canonical_scheme} URL '{raw_url}': {e}"))
    })?;

    let bucket = parsed.host_str().unwrap_or("").trim().to_string();
    if bucket.is_empty() {
        return Err(StorageError::InvalidConfig(format!(
            "invalid {canonical_scheme} URL '{raw_url}': missing bucket name"
        )));
    }

    let prefix = validate_relative_segments(raw_url, parsed.path())?;
    let mut endpoint = None;
    let mut region = None;
    let mut account_id = None;
    let mut path_style = None;

    for (k, v) in parsed.query_pairs() {
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        match k.as_ref() {
            "endpoint" => endpoint = Some(val.to_string()),
            "region" => region = Some(val.to_string()),
            "accountId" | "account_id" => account_id = Some(val.to_string()),
            "pathStyle" | "path_style" => path_style = parse_bool_param(val),
            _ => {}
        }
    }

    let sanitized_url = if prefix.is_empty() {
        format!("{canonical_scheme}://{bucket}")
    } else {
        format!("{canonical_scheme}://{bucket}/{prefix}")
    };

    Ok(ParsedRemoteUrl::S3 {
        provider,
        raw_url: raw_url.to_string(),
        sanitized_url,
        bucket,
        prefix,
        endpoint,
        region,
        account_id,
        path_style,
    })
}

fn parse_webdav_url(raw_url: &str, is_tls: bool) -> StorageResult<ParsedRemoteUrl> {
    let scheme = if is_tls { "webdavs://" } else { "webdav://" };
    let after = &raw_url[scheme.len()..];
    if after.is_empty() || after.starts_with('/') {
        return Err(StorageError::InvalidConfig(format!(
            "invalid WebDAV URL '{raw_url}': missing hostname"
        )));
    }

    let http_scheme = if is_tls { "https" } else { "http" };
    let parsed = Url::parse(&format!("{http_scheme}://{after}")).map_err(|e| {
        StorageError::InvalidConfig(format!("invalid WebDAV URL '{raw_url}': {e}"))
    })?;

    let host = parsed.host_str().unwrap_or("").trim();
    if host.is_empty() {
        return Err(StorageError::InvalidConfig(format!(
            "invalid WebDAV URL '{raw_url}': missing hostname"
        )));
    }

    let username = if parsed.username().is_empty() {
        None
    } else {
        Some(percent_decode_lossy(parsed.username()))
    };
    let password = parsed.password().map(percent_decode_lossy);

    let clean_path = parsed.path().trim_end_matches('/');
    let host_port = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    let http_base_url = format!("{http_scheme}://{host_port}{clean_path}");
    let sanitized_scheme = if is_tls { "webdavs" } else { "webdav" };
    let sanitized_url = format!("{sanitized_scheme}://{host_port}{clean_path}");

    Ok(ParsedRemoteUrl::WebDav {
        raw_url: raw_url.to_string(),
        sanitized_url,
        http_base_url,
        username,
        password,
    })
}

fn parse_gdrive_url(raw_url: &str) -> StorageResult<ParsedRemoteUrl> {
    let after = &raw_url["gdrive://".len()..];
    if after.is_empty() || after.starts_with('/') {
        return Err(StorageError::InvalidConfig(format!(
            "invalid gdrive URL '{raw_url}': missing folder name or space"
        )));
    }

    let without_trailing = after.trim_end_matches('/');
    if without_trailing.is_empty() {
        return Err(StorageError::InvalidConfig(format!(
            "invalid gdrive URL '{raw_url}': missing folder name or space"
        )));
    }

    let segments: Vec<&str> = without_trailing.split('/').collect();
    for seg in &segments {
        if seg.is_empty() {
            return Err(StorageError::InvalidConfig(format!(
                "invalid gdrive URL '{raw_url}': empty path segment"
            )));
        }
        let decoded = percent_decode_lossy(seg);
        if *seg == "."
            || *seg == ".."
            || decoded == "."
            || decoded == ".."
            || decoded.contains('/')
            || decoded.contains('\\')
            || contains_control_chars(&decoded)
        {
            return Err(StorageError::InvalidConfig(format!(
                "invalid gdrive URL '{raw_url}': unsafe path segment '{seg}'"
            )));
        }
    }

    let head = segments[0];
    if head == "appDataFolder" {
        let folder_path = segments[1..].join("/");
        let sanitized_url = if folder_path.is_empty() {
            "gdrive://appDataFolder".to_string()
        } else {
            format!("gdrive://appDataFolder/{folder_path}")
        };
        return Ok(ParsedRemoteUrl::GDrive {
            raw_url: raw_url.to_string(),
            sanitized_url,
            space: GdriveSpace::AppDataFolder,
            folder_path,
            root_folder_id: None,
        });
    }

    if head == "folder" {
        let Some(folder_id) = segments.get(1).copied() else {
            return Err(StorageError::InvalidConfig(format!(
                "invalid gdrive URL '{raw_url}': missing folder ID after gdrive://folder/"
            )));
        };
        if !folder_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(StorageError::InvalidConfig(format!(
                "invalid gdrive URL '{raw_url}': invalid Google Drive folder ID '{folder_id}'"
            )));
        }
        let folder_path = segments[2..].join("/");
        let sanitized_url = if folder_path.is_empty() {
            format!("gdrive://folder/{folder_id}")
        } else {
            format!("gdrive://folder/{folder_id}/{folder_path}")
        };
        return Ok(ParsedRemoteUrl::GDrive {
            raw_url: raw_url.to_string(),
            sanitized_url,
            space: GdriveSpace::Drive,
            folder_path,
            root_folder_id: Some(folder_id.to_string()),
        });
    }

    let folder_path = segments.join("/");
    let sanitized_url = format!("gdrive://{folder_path}");
    Ok(ParsedRemoteUrl::GDrive {
        raw_url: raw_url.to_string(),
        sanitized_url,
        space: GdriveSpace::Drive,
        folder_path,
        root_folder_id: None,
    })
}

fn parse_rclone_url(raw_url: &str) -> StorageResult<ParsedRemoteUrl> {
    let rest = raw_url["rclone://".len()..].trim_start_matches('/');
    let (raw_name, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx + 1..]),
        None => (rest, ""),
    };
    let remote_name = raw_name.trim_end_matches(':').trim();
    if remote_name.is_empty()
        || remote_name.starts_with('-')
        || remote_name.contains('\\')
        || remote_name == "."
        || remote_name == ".."
    {
        return Err(StorageError::InvalidConfig(format!(
            "invalid rclone URL '{raw_url}': missing or invalid remote name"
        )));
    }
    let remote_path = validate_relative_segments(raw_url, raw_path)?;
    let sanitized_url = if remote_path.is_empty() {
        format!("rclone://{remote_name}")
    } else {
        format!("rclone://{remote_name}/{remote_path}")
    };

    Ok(ParsedRemoteUrl::Rclone {
        raw_url: raw_url.to_string(),
        sanitized_url,
        remote_name: remote_name.to_string(),
        remote_path,
    })
}

fn parse_huma_server_url(raw_url: &str) -> StorageResult<ParsedRemoteUrl> {
    let http_equiv = if let Some(after) = raw_url.strip_prefix("huma-server://") {
        if after.is_empty() || after.starts_with('/') {
            return Err(StorageError::InvalidConfig(format!(
                "invalid huma-server URL '{raw_url}': missing hostname"
            )));
        }
        let lower = after.to_ascii_lowercase();
        let default_http = lower.starts_with("localhost")
            || lower.starts_with("127.0.0.1")
            || lower.starts_with("[::1]");
        if default_http {
            format!("http://{after}")
        } else {
            format!("https://{after}")
        }
    } else {
        raw_url.to_string()
    };

    let parsed = Url::parse(&http_equiv).map_err(|e| {
        StorageError::InvalidConfig(format!("invalid huma-server URL '{raw_url}': {e}"))
    })?;
    let host = parsed.host_str().unwrap_or("").trim();
    if host.is_empty() {
        return Err(StorageError::InvalidConfig(format!(
            "invalid huma-server URL '{raw_url}': missing hostname"
        )));
    }
    let port_part = match parsed.port() {
        Some(p) => format!(":{p}"),
        None => String::new(),
    };
    let clean_path = parsed.path().trim_end_matches('/');
    let base_url = format!("{}://{host}{port_part}{clean_path}", parsed.scheme());
    let sanitized_url = if raw_url.starts_with("huma-server://") {
        format!("huma-server://{host}{port_part}{clean_path}")
    } else {
        base_url.clone()
    };

    Ok(ParsedRemoteUrl::HumaServer {
        raw_url: raw_url.to_string(),
        sanitized_url,
        base_url,
    })
}

/// Parses any Huma v2 remote URL (`s3://`, `r2://`, `cf-r2://`, `oss://`, `webdav://`,
/// `webdavs://`, `gdrive://`, `local://`, `file://`, `rclone://`, `huma-server://`, `https://`,
/// `http://`, or a bare local directory path).
pub fn parse_remote_url(raw_url: &str) -> StorageResult<ParsedRemoteUrl> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(StorageError::InvalidConfig(
            "remote URL cannot be empty".to_string(),
        ));
    }
    if contains_control_chars(trimmed) {
        return Err(StorageError::InvalidConfig(format!(
            "invalid remote URL '{raw_url}': contains control characters"
        )));
    }

    if trimmed.starts_with("s3://") {
        return parse_s3_like_url(trimmed, "s3://", S3Provider::AwsS3, "s3");
    }
    if trimmed.starts_with("r2://") {
        return parse_s3_like_url(trimmed, "r2://", S3Provider::CloudflareR2, "r2");
    }
    if trimmed.starts_with("cf-r2://") {
        return parse_s3_like_url(trimmed, "cf-r2://", S3Provider::CloudflareR2, "cf-r2");
    }
    if trimmed.starts_with("oss://") {
        return parse_s3_like_url(trimmed, "oss://", S3Provider::AliyunOss, "oss");
    }
    if trimmed.starts_with("webdavs://") {
        return parse_webdav_url(trimmed, true);
    }
    if trimmed.starts_with("webdav://") {
        return parse_webdav_url(trimmed, false);
    }
    if trimmed.starts_with("gdrive://") {
        return parse_gdrive_url(trimmed);
    }
    if trimmed.starts_with("rclone://") {
        return parse_rclone_url(trimmed);
    }
    if trimmed.starts_with("huma-server://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
    {
        return parse_huma_server_url(trimmed);
    }
    if let Some(after) = trimmed.strip_prefix("local://") {
        if after.is_empty() {
            return Err(StorageError::InvalidConfig(
                "invalid local:// URL: path cannot be empty".to_string(),
            ));
        }
        let local_path = expand_tilde_path(after);
        let sanitized_url = format!("local://{}", local_path.display());
        return Ok(ParsedRemoteUrl::Local {
            raw_url: trimmed.to_string(),
            sanitized_url,
            local_path,
        });
    }
    if let Some(after) = trimmed.strip_prefix("file://") {
        if after.is_empty() {
            return Err(StorageError::InvalidConfig(
                "invalid file:// URL: path cannot be empty".to_string(),
            ));
        }
        let local_path = expand_tilde_path(after);
        let sanitized_url = format!("local://{}", local_path.display());
        return Ok(ParsedRemoteUrl::Local {
            raw_url: trimmed.to_string(),
            sanitized_url,
            local_path,
        });
    }

    // Reject unknown explicit schemes (`ftp://`, `ssh://`, etc.) cleanly instead of treating them as paths.
    if let Some(idx) = trimmed.find("://") {
        let scheme = &trimmed[..idx];
        if !scheme.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return Err(StorageError::InvalidConfig(format!(
                "unsupported remote URL scheme '{scheme}://'"
            )));
        }
    }

    let local_path = expand_tilde_path(trimmed);
    let sanitized_url = format!("local://{}", local_path.display());
    Ok(ParsedRemoteUrl::Local {
        raw_url: trimmed.to_string(),
        sanitized_url,
        local_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_v2_remote_schemes() {
        let s3 = parse_remote_url("s3://my-bucket/team/prod?region=us-west-2&pathStyle=true")
            .unwrap();
        assert_eq!(s3.kind(), RemoteKind::S3);
        assert_eq!(s3.sanitized_url(), "s3://my-bucket/team/prod");
        match s3 {
            ParsedRemoteUrl::S3 {
                provider,
                bucket,
                prefix,
                region,
                path_style,
                ..
            } => {
                assert_eq!(provider, S3Provider::AwsS3);
                assert_eq!(bucket, "my-bucket");
                assert_eq!(prefix, "team/prod");
                assert_eq!(region.as_deref(), Some("us-west-2"));
                assert_eq!(path_style, Some(true));
            }
            other => panic!("expected S3, got {other:?}"),
        }

        let r2 = parse_remote_url("r2://huma-vault/sub?accountId=acct123").unwrap();
        assert_eq!(r2.kind(), RemoteKind::CfR2);
        assert_eq!(r2.sanitized_url(), "r2://huma-vault/sub");

        let cfr2 = parse_remote_url("cf-r2://huma-vault/prefix/").unwrap();
        assert_eq!(cfr2.kind(), RemoteKind::CfR2);
        assert_eq!(cfr2.sanitized_url(), "cf-r2://huma-vault/prefix");

        let oss = parse_remote_url("oss://cn-vault/huma?region=cn-hangzhou").unwrap();
        assert_eq!(oss.kind(), RemoteKind::Oss);
        assert_eq!(oss.sanitized_url(), "oss://cn-vault/huma");

        let dav =
            parse_remote_url("webdavs://alice:s%40cret@dav.example.com:8443/remote.php/dav/")
                .unwrap();
        assert_eq!(dav.kind(), RemoteKind::WebDav);
        assert_eq!(
            dav.sanitized_url(),
            "webdavs://dav.example.com:8443/remote.php/dav"
        );
        match dav {
            ParsedRemoteUrl::WebDav {
                http_base_url,
                username,
                password,
                ..
            } => {
                assert_eq!(
                    http_base_url,
                    "https://dav.example.com:8443/remote.php/dav"
                );
                assert_eq!(username.as_deref(), Some("alice"));
                assert_eq!(password.as_deref(), Some("s@cret"));
            }
            other => panic!("expected WebDav, got {other:?}"),
        }

        let gd1 = parse_remote_url("gdrive://HumaSync/work").unwrap();
        assert_eq!(gd1.kind(), RemoteKind::GDrive);
        assert_eq!(gd1.sanitized_url(), "gdrive://HumaSync/work");

        let gd2 = parse_remote_url("gdrive://folder/1AbC_def-23/v2").unwrap();
        match gd2 {
            ParsedRemoteUrl::GDrive {
                space,
                root_folder_id,
                folder_path,
                ..
            } => {
                assert_eq!(space, GdriveSpace::Drive);
                assert_eq!(root_folder_id.as_deref(), Some("1AbC_def-23"));
                assert_eq!(folder_path, "v2");
            }
            other => panic!("expected GDrive, got {other:?}"),
        }

        let gd3 = parse_remote_url("gdrive://appDataFolder/vault").unwrap();
        match gd3 {
            ParsedRemoteUrl::GDrive {
                space, folder_path, ..
            } => {
                assert_eq!(space, GdriveSpace::AppDataFolder);
                assert_eq!(folder_path, "vault");
            }
            other => panic!("expected GDrive, got {other:?}"),
        }

        let local1 = parse_remote_url("local:///tmp/huma-vault").unwrap();
        assert_eq!(local1.kind(), RemoteKind::Local);
        match local1 {
            ParsedRemoteUrl::Local { local_path, .. } => {
                assert_eq!(local_path, PathBuf::from("/tmp/huma-vault"));
            }
            other => panic!("expected Local, got {other:?}"),
        }

        let local2 = parse_remote_url("/var/backups/huma").unwrap();
        assert_eq!(local2.kind(), RemoteKind::Local);

        let rclone = parse_remote_url("rclone://huma-gdrive:/backups/huma").unwrap();
        assert_eq!(rclone.kind(), RemoteKind::Rclone);
        match rclone {
            ParsedRemoteUrl::Rclone {
                remote_name,
                remote_path,
                ..
            } => {
                assert_eq!(remote_name, "huma-gdrive");
                assert_eq!(remote_path, "backups/huma");
            }
            other => panic!("expected Rclone, got {other:?}"),
        }

        let srv1 = parse_remote_url("huma-server://sync.corp.internal:8443/v2").unwrap();
        assert_eq!(srv1.kind(), RemoteKind::HumaServer);
        match srv1 {
            ParsedRemoteUrl::HumaServer { base_url, .. } => {
                assert_eq!(base_url, "https://sync.corp.internal:8443/v2");
            }
            other => panic!("expected HumaServer, got {other:?}"),
        }

        let srv2 = parse_remote_url("https://huma.example.com/api").unwrap();
        assert_eq!(srv2.kind(), RemoteKind::HumaServer);
    }

    #[test]
    fn rejects_unsafe_and_malformed_urls() {
        assert!(parse_remote_url("").is_err());
        assert!(parse_remote_url("s3://").is_err());
        assert!(parse_remote_url("s3://bucket/../escape").is_err());
        assert!(parse_remote_url("gdrive://folder/").is_err());
        assert!(parse_remote_url("gdrive://Huma/%2e%2e/secret").is_err());
        assert!(parse_remote_url("gdrive://ok\nnewline").is_err());
        assert!(parse_remote_url("ftp://example.com/foo").is_err());
        // Reject rclone:// remote names starting with '-' (CLI flag injection)
        assert!(parse_remote_url("rclone://--config=/tmp/evil.conf/vault").is_err());
        assert!(parse_remote_url("rclone://-v/vault").is_err());
        assert!(parse_remote_url("rclone://-bad:/vault").is_err());
    }
}
