//! 100% pure-Rust Google Drive REST API v3 [`ObjectStore`] over `reqwest`:
//! - Supports `gdrive://<folder>`, `gdrive://folder/<id>`, and `gdrive://appDataFolder`
//! - Single-flight mutex OAuth 2.0 token refresh (proactive 120s margin + HTTP 401 retry)
//! - Simple multipart upload (`<= 5 MiB`) AND resumable chunked upload (`> 5 MiB`, HTTP `308`)
//! - Hierarchical path-to-folder-ID cache + paginated `files.list` (`nextPageToken`)
//! - Live `storage_quota()` via `GET /drive/v3/about?fields=storageQuota(...)` (15 GiB, 30 TB, unlimited Workspace)

use crate::stores::{
    build_http_client, compute_retry_delay, format_http_range_header, is_transient_status,
    normalize_object_key, normalize_prefix, sanitize_error_snippet, slice_range_bytes,
};
use crate::url::GdriveSpace;
use crate::{
    ObjectMeta, ObjectPayload, ObjectStore, ProviderStorageQuota, PutOptions, PutReceipt,
    RemoteKind, StorageError, StorageResult, VerifyReport,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rand::RngCore;
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{Mutex, RwLock};
use url::Url;

pub const GOOGLE_OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const GOOGLE_DRIVE_API_BASE_URL: &str = "https://www.googleapis.com/drive/v3";
pub const GOOGLE_DRIVE_UPLOAD_BASE_URL: &str = "https://www.googleapis.com/upload/drive/v3";
pub const GOOGLE_DRIVE_FOLDER_MIME_TYPE: &str = "application/vnd.google-apps.folder";
pub const GOOGLE_DRIVE_SIMPLE_UPLOAD_LIMIT_BYTES: usize = 5 * 1024 * 1024; // 5 MiB
pub const GOOGLE_DRIVE_RESUMABLE_CHUNK_BYTES: usize = 8 * 1024 * 1024; // 8 MiB (multiple of 256 KiB)

const ACCESS_TOKEN_REFRESH_MARGIN_SECS: i64 = 120;
const DRIVE_FILE_FIELDS: &str = "id,name,version,md5Checksum,size,modifiedTime,mimeType";

/// Refreshed OAuth 2.0 token payload passed to [`TokenRefreshCallback`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshedOAuthToken {
    pub access_token: String,
    pub access_token_expires_at: Option<String>,
    pub refresh_token: Option<String>,
}

/// Optional callback invoked whenever [`GoogleDriveObjectStore`] refreshes its OAuth access token.
pub type TokenRefreshCallback = Arc<dyn Fn(RefreshedOAuthToken) + Send + Sync>;

/// Configuration for [`GoogleDriveObjectStore`].
#[derive(Clone)]
pub struct GoogleDriveConfig {
    pub space: GdriveSpace,
    pub folder_path: String,
    pub root_folder_id: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub refresh_token: Option<String>,
    pub access_token: Option<String>,
    pub access_token_expires_at: Option<String>,
    pub account_email: Option<String>,
    pub api_base_url: String,
    pub upload_base_url: String,
    pub token_url: String,
    pub resumable_threshold_bytes: usize,
    pub resumable_chunk_bytes: usize,
    pub max_retries: usize,
    pub retry_base_delay_ms: u64,
    pub on_token_refreshed: Option<TokenRefreshCallback>,
}

impl fmt::Debug for GoogleDriveConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleDriveConfig")
            .field("space", &self.space)
            .field("folder_path", &self.folder_path)
            .field("root_folder_id", &self.root_folder_id)
            .field("client_id", &self.client_id)
            .field("api_base_url", &self.api_base_url)
            .field("upload_base_url", &self.upload_base_url)
            .field("resumable_threshold_bytes", &self.resumable_threshold_bytes)
            .finish()
    }
}

impl Default for GoogleDriveConfig {
    fn default() -> Self {
        Self {
            space: GdriveSpace::Drive,
            folder_path: String::new(),
            root_folder_id: None,
            client_id: None,
            client_secret: None,
            refresh_token: None,
            access_token: None,
            access_token_expires_at: None,
            account_email: None,
            api_base_url: GOOGLE_DRIVE_API_BASE_URL.to_string(),
            upload_base_url: GOOGLE_DRIVE_UPLOAD_BASE_URL.to_string(),
            token_url: GOOGLE_OAUTH_TOKEN_URL.to_string(),
            resumable_threshold_bytes: GOOGLE_DRIVE_SIMPLE_UPLOAD_LIMIT_BYTES,
            resumable_chunk_bytes: GOOGLE_DRIVE_RESUMABLE_CHUNK_BYTES,
            max_retries: 4,
            retry_base_delay_ms: 200,
            on_token_refreshed: None,
        }
    }
}

#[derive(Debug, Clone)]
struct TokenState {
    access_token: Option<String>,
    access_token_expires_at: Option<String>,
    refresh_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveFileMeta {
    id: String,
    name: String,
    #[serde(default)]
    version: Option<serde_json::Value>,
    #[serde(default)]
    md5_checksum: Option<String>,
    #[serde(default)]
    size: Option<serde_json::Value>,
    #[serde(default)]
    modified_time: Option<String>,
    #[serde(default)]
    mime_type: Option<String>,
    #[serde(default)]
    trashed: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveFilesListResponse {
    #[serde(default)]
    files: Vec<DriveFileMeta>,
    #[serde(default)]
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveAboutResponse {
    #[serde(default)]
    user: Option<DriveAboutUser>,
    #[serde(default)]
    storage_quota: Option<DriveAboutStorageQuota>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveAboutUser {
    #[serde(default)]
    email_address: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveAboutStorageQuota {
    #[serde(default)]
    pub limit: Option<serde_json::Value>,
    #[serde(default)]
    pub usage: Option<serde_json::Value>,
    #[serde(default)]
    pub usage_in_drive: Option<serde_json::Value>,
    #[serde(default)]
    pub usage_in_drive_trash: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct OAuthTokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<serde_json::Value>,
}

/// Escapes a string literal for Google Drive v3 `q=` search queries (backslashes first, then `'`).
pub fn escape_drive_query_value(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

fn parse_json_u64(val: Option<&serde_json::Value>) -> Option<u64> {
    match val? {
        serde_json::Value::Number(n) => n.as_u64(),
        serde_json::Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

/// Parses a Google Drive v3 `about.storageQuota` object into a normalized [`ProviderStorageQuota`].
///
/// Handles 15 GiB consumer plans, 2 TB / 30 TB paid plans, and Google Workspace unlimited/pooled
/// storage (where `limit` is omitted or zero while `usage` is present).
pub fn parse_gdrive_storage_quota(
    raw: Option<&DriveAboutStorageQuota>,
) -> Option<ProviderStorageQuota> {
    let raw = raw?;
    let limit = parse_json_u64(raw.limit.as_ref());
    let usage = parse_json_u64(raw.usage.as_ref());
    let usage_in_drive = parse_json_u64(raw.usage_in_drive.as_ref());
    let trashed_bytes = parse_json_u64(raw.usage_in_drive_trash.as_ref());
    let used_bytes = usage.or(usage_in_drive);

    if let Some(total) = limit.filter(|&l| l > 0) {
        return Some(ProviderStorageQuota {
            total_bytes: Some(total),
            used_bytes,
            free_bytes: used_bytes.map(|u| total.saturating_sub(u)),
            trashed_bytes,
            unlimited: false,
            source: "gdrive-about".to_string(),
        });
    }

    // Google Workspace unlimited/pooled storage omits `limit` (or returns 0) while returning usage
    if used_bytes.is_some() || trashed_bytes.is_some() {
        return Some(ProviderStorageQuota {
            total_bytes: None,
            used_bytes,
            free_bytes: None,
            trashed_bytes,
            unlimited: true,
            source: "gdrive-about".to_string(),
        });
    }

    None
}

fn extract_etag(meta: &DriveFileMeta) -> Option<String> {
    if let Some(ref v) = meta.version {
        let s = match v {
            serde_json::Value::String(st) => st.trim().to_string(),
            serde_json::Value::Number(n) => n.to_string(),
            _ => String::new(),
        };
        if !s.is_empty() {
            return Some(s);
        }
    }
    meta.md5_checksum
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn parse_resumable_range_end(range_header: Option<&str>) -> Option<usize> {
    let trimmed = range_header?.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rest = lower.strip_prefix("bytes=0-")?;
    rest.parse::<usize>().ok()
}

fn build_multipart_related_body(
    boundary: &str,
    metadata: &serde_json::Value,
    media_bytes: &[u8],
    content_type: &str,
) -> Vec<u8> {
    let meta_json = serde_json::to_string(metadata).expect("metadata json serialization");
    let preamble = format!(
        "--{boundary}\r\n\
         Content-Type: application/json; charset=UTF-8\r\n\r\n\
         {meta_json}\r\n\
         --{boundary}\r\n\
         Content-Type: {content_type}\r\n\r\n"
    );
    let epilogue = format!("\r\n--{boundary}--");
    let mut body = Vec::with_capacity(preamble.len() + media_bytes.len() + epilogue.len());
    body.extend_from_slice(preamble.as_bytes());
    body.extend_from_slice(media_bytes);
    body.extend_from_slice(epilogue.as_bytes());
    body
}

fn split_object_key(key: &str) -> StorageResult<(Vec<String>, String)> {
    let norm = normalize_object_key(key)?;
    let mut parts: Vec<String> = norm.split('/').map(ToString::to_string).collect();
    let file_name = parts
        .pop()
        .ok_or_else(|| StorageError::InvalidConfig("Google Drive key cannot be empty".into()))?;
    Ok((parts, file_name))
}

/// Pure-Rust Google Drive REST API v3 [`ObjectStore`].
pub struct GoogleDriveObjectStore {
    space: GdriveSpace,
    folder_path_segments: Vec<String>,
    root_folder_id: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    api_base_url: String,
    upload_base_url: String,
    token_url: String,
    resumable_threshold_bytes: usize,
    resumable_chunk_bytes: usize,
    max_retries: usize,
    retry_base_delay_ms: u64,
    on_token_refreshed: Option<TokenRefreshCallback>,
    client: reqwest::Client,
    token_state: RwLock<TokenState>,
    refresh_mutex: Mutex<()>,
    folder_id_cache: RwLock<HashMap<String, String>>,
    folder_create_mutex: Mutex<()>,
}

impl fmt::Debug for GoogleDriveObjectStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleDriveObjectStore")
            .field("space", &self.space)
            .field("folder_path_segments", &self.folder_path_segments)
            .field("root_folder_id", &self.root_folder_id)
            .field("api_base_url", &self.api_base_url)
            .finish()
    }
}

impl GoogleDriveObjectStore {
    pub fn new(config: GoogleDriveConfig) -> StorageResult<Self> {
        let folder_path_segments = config
            .folder_path
            .trim_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();

        let client = build_http_client()?;
        Ok(Self {
            space: config.space,
            folder_path_segments,
            root_folder_id: config.root_folder_id,
            client_id: config.client_id.filter(|s| !s.trim().is_empty()),
            client_secret: config.client_secret.filter(|s| !s.trim().is_empty()),
            api_base_url: config.api_base_url.trim_end_matches('/').to_string(),
            upload_base_url: config.upload_base_url.trim_end_matches('/').to_string(),
            token_url: config.token_url.trim().to_string(),
            resumable_threshold_bytes: config.resumable_threshold_bytes,
            resumable_chunk_bytes: config.resumable_chunk_bytes.max(256 * 1024),
            max_retries: config.max_retries,
            retry_base_delay_ms: config.retry_base_delay_ms,
            on_token_refreshed: config.on_token_refreshed,
            client,
            token_state: RwLock::new(TokenState {
                access_token: config.access_token.filter(|s| !s.trim().is_empty()),
                access_token_expires_at: config
                    .access_token_expires_at
                    .filter(|s| !s.trim().is_empty()),
                refresh_token: config.refresh_token.filter(|s| !s.trim().is_empty()),
            }),
            refresh_mutex: Mutex::new(()),
            folder_id_cache: RwLock::new(HashMap::new()),
            folder_create_mutex: Mutex::new(()),
        })
    }

    fn is_expiring_soon(state: &TokenState) -> bool {
        let Some(ref token) = state.access_token else {
            return true;
        };
        if token.is_empty() {
            return true;
        }
        let Some(ref exp_str) = state.access_token_expires_at else {
            return false;
        };
        let Ok(exp_dt) = DateTime::parse_from_rfc3339(exp_str) else {
            return false;
        };
        exp_dt.with_timezone(&Utc) <= Utc::now() + ChronoDuration::seconds(ACCESS_TOKEN_REFRESH_MARGIN_SECS)
    }

    /// Single-flight mutex OAuth 2.0 access-token refresh.
    async fn refresh_token_single_flight(&self, stale_token: Option<&str>) -> StorageResult<String> {
        let _guard = self.refresh_mutex.lock().await;

        // Re-check inside lock: another concurrent task may have ALREADY refreshed!
        {
            let state = self.token_state.read().await;
            if let Some(ref cur) = state.access_token {
                let changed = stale_token.is_some_and(|st| st != cur.as_str());
                if (changed || stale_token.is_none()) && !Self::is_expiring_soon(&state) {
                    return Ok(cur.clone());
                }
            }
        }

        let refresh_token = {
            let state = self.token_state.read().await;
            state.refresh_token.clone()
        }
        .ok_or_else(|| {
            StorageError::Auth(
                "Google Drive access token is missing or expired and no refresh token is configured"
                    .to_string(),
            )
        })?;

        let client_id = self.client_id.as_deref().ok_or_else(|| {
            StorageError::Auth(
                "Google Drive OAuth token refresh requires a client_id".to_string(),
            )
        })?;

        let mut form = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.as_str()),
            ("client_id", client_id),
        ];
        if let Some(ref secret) = self.client_secret {
            form.push(("client_secret", secret.as_str()));
        }

        let res = self
            .client
            .post(&self.token_url)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&form)
            .send()
            .await
            .map_err(|e| {
                StorageError::Transport(format!("Google OAuth token refresh network error: {e}"))
            })?;

        let status = res.status();
        if !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::Auth(format!(
                "Google OAuth token refresh failed (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }

        let parsed: OAuthTokenResponse = res.json().await.map_err(|e| {
            StorageError::Serialization(format!("invalid Google OAuth token response JSON: {e}"))
        })?;

        let expires_at = parse_json_u64(parsed.expires_in.as_ref())
            .filter(|&s| s > 0)
            .map(|secs| (Utc::now() + ChronoDuration::seconds(secs as i64)).to_rfc3339());

        let new_access = parsed.access_token.trim().to_string();
        if new_access.is_empty() {
            return Err(StorageError::Auth(
                "Google OAuth token refresh returned empty access_token".to_string(),
            ));
        }

        {
            let mut state = self.token_state.write().await;
            state.access_token = Some(new_access.clone());
            state.access_token_expires_at = expires_at.clone();
            if let Some(ref new_rt) = parsed.refresh_token {
                if !new_rt.trim().is_empty() {
                    state.refresh_token = Some(new_rt.trim().to_string());
                }
            }
        }

        if let Some(ref cb) = self.on_token_refreshed {
            cb(RefreshedOAuthToken {
                access_token: new_access.clone(),
                access_token_expires_at: expires_at,
                refresh_token: parsed.refresh_token,
            });
        }

        Ok(new_access)
    }

    async fn ensure_access_token(&self) -> StorageResult<String> {
        let can_refresh;
        {
            let state = self.token_state.read().await;
            if let Some(ref token) = state.access_token {
                if !Self::is_expiring_soon(&state) {
                    return Ok(token.clone());
                }
            }
            can_refresh = state.refresh_token.is_some() && self.client_id.is_some();
            if !can_refresh {
                if let Some(ref token) = state.access_token {
                    return Ok(token.clone());
                }
            }
        }

        if can_refresh {
            return self.refresh_token_single_flight(None).await;
        }

        Err(StorageError::Auth(
            "missing Google Drive credentials (access_token or refresh_token + client_id)"
                .to_string(),
        ))
    }

    async fn can_refresh(&self) -> bool {
        self.client_id.is_some() && self.token_state.read().await.refresh_token.is_some()
    }

    /// Executes an authenticated Google Drive HTTP call with automatic single-flight 401 refresh
    /// and transient 429/5xx exponential-backoff retries.
    async fn drive_send<F>(&self, build_req: F) -> StorageResult<reqwest::Response>
    where
        F: Fn(&reqwest::Client, &str) -> reqwest::RequestBuilder,
    {
        let mut token = self.ensure_access_token().await?;
        let mut retried_auth = false;
        let mut attempt = 0usize;

        loop {
            let res = match build_req(&self.client, &token).send().await {
                Ok(r) => r,
                Err(err) => {
                    if attempt < self.max_retries {
                        let delay = compute_retry_delay(attempt, self.retry_base_delay_ms, None);
                        tokio::time::sleep(delay).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(StorageError::Transport(format!(
                        "Google Drive network error: {err}"
                    )));
                }
            };

            let status = res.status();
            if status == StatusCode::UNAUTHORIZED && !retried_auth && self.can_refresh().await {
                retried_auth = true;
                let _ = res.bytes().await;
                token = self.refresh_token_single_flight(Some(&token)).await?;
                continue;
            }

            if is_transient_status(status) && attempt < self.max_retries {
                let retry_after = res
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .map(ToString::to_string);
                let _ = res.bytes().await;
                let delay = compute_retry_delay(
                    attempt,
                    self.retry_base_delay_ms,
                    retry_after.as_deref(),
                );
                tokio::time::sleep(delay).await;
                attempt += 1;
                continue;
            }

            return Ok(res);
        }
    }

    fn base_parent_id(&self) -> &str {
        match self.space {
            GdriveSpace::AppDataFolder => "appDataFolder",
            GdriveSpace::Drive => self.root_folder_id.as_deref().unwrap_or("root"),
        }
    }

    async fn list_files_by_query(
        &self,
        q: &str,
        page_size: usize,
        fields: &str,
        follow_pagination: bool,
    ) -> StorageResult<Vec<DriveFileMeta>> {
        let mut collected = Vec::new();
        let mut page_token: Option<String> = None;
        let mut seen_tokens: HashSet<String> = HashSet::new();

        loop {
            let mut url = Url::parse(&format!("{}/files", self.api_base_url)).map_err(|e| {
                StorageError::InvalidConfig(format!("invalid Google Drive api_base_url: {e}"))
            })?;
            {
                let mut pairs = url.query_pairs_mut();
                pairs.append_pair("spaces", self.space.as_api_space());
                pairs.append_pair("q", q);
                pairs.append_pair("orderBy", "modifiedTime desc");
                pairs.append_pair("pageSize", &page_size.to_string());
                let field_spec = if follow_pagination {
                    format!("nextPageToken,files({fields})")
                } else {
                    format!("files({fields})")
                };
                pairs.append_pair("fields", &field_spec);
                if let Some(ref pt) = page_token {
                    pairs.append_pair("pageToken", pt);
                }
            }

            let url_str = url.to_string();
            let res = self
                .drive_send(|client, token| {
                    client
                        .get(&url_str)
                        .bearer_auth(token)
                        .header(reqwest::header::ACCEPT, "application/json")
                })
                .await?;

            let status = res.status();
            if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                let body = res.text().await.unwrap_or_default();
                return Err(StorageError::Auth(format!(
                    "Google Drive files.list denied (HTTP {}): {}",
                    status.as_u16(),
                    sanitize_error_snippet(&body)
                )));
            }
            if !status.is_success() {
                let body = res.text().await.unwrap_or_default();
                return Err(StorageError::Transport(format!(
                    "Google Drive files.list failed (HTTP {}): {}",
                    status.as_u16(),
                    sanitize_error_snippet(&body)
                )));
            }

            let parsed: DriveFilesListResponse = res.json().await.map_err(|e| {
                StorageError::Serialization(format!("invalid Google Drive files.list JSON: {e}"))
            })?;
            collected.extend(parsed.files);

            if !follow_pagination {
                break;
            }
            let Some(next) = parsed.next_page_token.filter(|s| !s.is_empty()) else {
                break;
            };
            if !seen_tokens.insert(next.clone()) {
                break;
            }
            page_token = Some(next);
        }

        Ok(collected)
    }

    async fn find_folder(&self, parent_id: &str, name: &str) -> StorageResult<Option<String>> {
        let q = format!(
            "name = '{}' and '{}' in parents and mimeType = '{}' and trashed = false",
            escape_drive_query_value(name),
            escape_drive_query_value(parent_id),
            GOOGLE_DRIVE_FOLDER_MIME_TYPE
        );
        let files = self.list_files_by_query(&q, 1, "id,name", false).await?;
        Ok(files.into_iter().next().map(|f| f.id))
    }

    async fn create_folder(&self, parent_id: &str, name: &str) -> StorageResult<String> {
        let url = format!("{}/files?fields=id,name", self.api_base_url);
        let payload = serde_json::json!({
            "name": name,
            "mimeType": GOOGLE_DRIVE_FOLDER_MIME_TYPE,
            "parents": [parent_id],
        });
        let body_bytes = serde_json::to_vec(&payload)?;

        let res = self
            .drive_send(|client, token| {
                client
                    .post(&url)
                    .bearer_auth(token)
                    .header(
                        reqwest::header::CONTENT_TYPE,
                        "application/json; charset=UTF-8",
                    )
                    .header(reqwest::header::ACCEPT, "application/json")
                    .body(body_bytes.clone())
            })
            .await?;

        let status = res.status();
        if !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::Transport(format!(
                "Google Drive folder creation for '{name}' failed (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }

        let created: DriveFileMeta = res.json().await.map_err(|e| {
            StorageError::Serialization(format!("invalid Drive folder creation response: {e}"))
        })?;
        Ok(created.id)
    }

    async fn ensure_single_folder(&self, parent_id: &str, name: &str) -> StorageResult<String> {
        let cache_key = format!("{parent_id}\0{name}");
        if let Some(id) = self.folder_id_cache.read().await.get(&cache_key).cloned() {
            return Ok(id);
        }

        let _lock = self.folder_create_mutex.lock().await;
        if let Some(id) = self.folder_id_cache.read().await.get(&cache_key).cloned() {
            return Ok(id);
        }

        let id = match self.find_folder(parent_id, name).await? {
            Some(existing) => existing,
            None => self.create_folder(parent_id, name).await?,
        };
        self.folder_id_cache
            .write()
            .await
            .insert(cache_key, id.clone());
        Ok(id)
    }

    async fn resolve_folder_path(
        &self,
        extra_segments: &[String],
        create_if_missing: bool,
    ) -> StorageResult<Option<String>> {
        let mut current = self.base_parent_id().to_string();
        for seg in self
            .folder_path_segments
            .iter()
            .chain(extra_segments.iter())
        {
            let cache_key = format!("{current}\0{seg}");
            if let Some(cached) = self.folder_id_cache.read().await.get(&cache_key).cloned() {
                current = cached;
                continue;
            }
            if create_if_missing {
                current = self.ensure_single_folder(&current, seg).await?;
            } else {
                let Some(found) = self.find_folder(&current, seg).await? else {
                    return Ok(None);
                };
                self.folder_id_cache
                    .write()
                    .await
                    .insert(cache_key, found.clone());
                current = found;
            }
        }
        Ok(Some(current))
    }

    async fn find_files_in_folder(
        &self,
        parent_id: &str,
        file_name: &str,
        all_pages: bool,
    ) -> StorageResult<Vec<DriveFileMeta>> {
        let q = format!(
            "name = '{}' and '{}' in parents and mimeType != '{}' and trashed = false",
            escape_drive_query_value(file_name),
            escape_drive_query_value(parent_id),
            GOOGLE_DRIVE_FOLDER_MIME_TYPE
        );
        self.list_files_by_query(&q, if all_pages { 100 } else { 10 }, DRIVE_FILE_FIELDS, all_pages)
            .await
    }

    async fn upload_small(
        &self,
        parent_id: &str,
        file_name: &str,
        existing_id: Option<&str>,
        bytes: &[u8],
        content_type: &str,
    ) -> StorageResult<DriveFileMeta> {
        if let Some(file_id) = existing_id {
            let mut url =
                Url::parse(&format!("{}/files/{file_id}", self.upload_base_url)).map_err(|e| {
                    StorageError::InvalidConfig(format!("invalid upload URL: {e}"))
                })?;
            url.query_pairs_mut()
                .append_pair("uploadType", "media")
                .append_pair("fields", DRIVE_FILE_FIELDS);
            let url_str = url.to_string();
            let res = self
                .drive_send(|client, token| {
                    client
                        .patch(&url_str)
                        .bearer_auth(token)
                        .header(reqwest::header::CONTENT_TYPE, content_type)
                        .header(reqwest::header::ACCEPT, "application/json")
                        .body(bytes.to_vec())
                })
                .await?;
            let status = res.status();
            if status == StatusCode::PRECONDITION_FAILED {
                return Err(StorageError::PreconditionFailed {
                    key: file_name.to_string(),
                });
            }
            if !status.is_success() {
                let body = res.text().await.unwrap_or_default();
                return Err(StorageError::Transport(format!(
                    "Google Drive media update for '{file_name}' failed (HTTP {}): {}",
                    status.as_u16(),
                    sanitize_error_snippet(&body)
                )));
            }
            return res.json().await.map_err(|e| {
                StorageError::Serialization(format!("invalid Drive media update JSON: {e}"))
            });
        }

        let mut rand_buf = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut rand_buf);
        let boundary = format!("huma_gdrive_{}", hex::encode(rand_buf));
        let body = build_multipart_related_body(
            &boundary,
            &serde_json::json!({ "name": file_name, "parents": [parent_id] }),
            bytes,
            content_type,
        );
        let multipart_ct = format!("multipart/related; boundary={boundary}");

        let mut url = Url::parse(&format!("{}/files", self.upload_base_url))
            .map_err(|e| StorageError::InvalidConfig(format!("invalid upload URL: {e}")))?;
        url.query_pairs_mut()
            .append_pair("uploadType", "multipart")
            .append_pair("fields", DRIVE_FILE_FIELDS);
        let url_str = url.to_string();

        let res = self
            .drive_send(|client, token| {
                client
                    .post(&url_str)
                    .bearer_auth(token)
                    .header(reqwest::header::CONTENT_TYPE, &multipart_ct)
                    .header(reqwest::header::ACCEPT, "application/json")
                    .body(body.clone())
            })
            .await?;

        let status = res.status();
        if status == StatusCode::PRECONDITION_FAILED {
            return Err(StorageError::PreconditionFailed {
                key: file_name.to_string(),
            });
        }
        if !status.is_success() {
            let body_txt = res.text().await.unwrap_or_default();
            return Err(StorageError::Transport(format!(
                "Google Drive multipart upload for '{file_name}' failed (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body_txt)
            )));
        }

        res.json().await.map_err(|e| {
            StorageError::Serialization(format!("invalid Drive multipart upload JSON: {e}"))
        })
    }

    async fn upload_resumable(
        &self,
        parent_id: &str,
        file_name: &str,
        existing_id: Option<&str>,
        bytes: &[u8],
        content_type: &str,
    ) -> StorageResult<DriveFileMeta> {
        let base_path = match existing_id {
            Some(id) => format!("{}/files/{id}", self.upload_base_url),
            None => format!("{}/files", self.upload_base_url),
        };
        let mut init_url = Url::parse(&base_path)
            .map_err(|e| StorageError::InvalidConfig(format!("invalid upload URL: {e}")))?;
        init_url
            .query_pairs_mut()
            .append_pair("uploadType", "resumable")
            .append_pair("fields", DRIVE_FILE_FIELDS);
        let init_url_str = init_url.to_string();
        let init_method = if existing_id.is_some() {
            Method::PATCH
        } else {
            Method::POST
        };
        let init_meta = if existing_id.is_some() {
            serde_json::json!({ "name": file_name })
        } else {
            serde_json::json!({ "name": file_name, "parents": [parent_id] })
        };
        let init_body = serde_json::to_vec(&init_meta)?;
        let total = bytes.len();

        let init_res = self
            .drive_send(|client, token| {
                client
                    .request(init_method.clone(), &init_url_str)
                    .bearer_auth(token)
                    .header(
                        reqwest::header::CONTENT_TYPE,
                        "application/json; charset=UTF-8",
                    )
                    .header("X-Upload-Content-Type", content_type)
                    .header("X-Upload-Content-Length", total.to_string())
                    .header(reqwest::header::ACCEPT, "application/json")
                    .body(init_body.clone())
            })
            .await?;

        let init_status = init_res.status();
        if init_status == StatusCode::PRECONDITION_FAILED {
            return Err(StorageError::PreconditionFailed {
                key: file_name.to_string(),
            });
        }
        if !init_status.is_success() {
            let body = init_res.text().await.unwrap_or_default();
            return Err(StorageError::Transport(format!(
                "Google Drive resumable upload init for '{file_name}' failed (HTTP {}): {}",
                init_status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }

        let raw_location = init_res
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string)
            .ok_or_else(|| {
                StorageError::Transport(format!(
                    "Google Drive resumable upload init for '{file_name}' omitted Location header"
                ))
            })?;
        let _ = init_res.bytes().await;

        let upload_base = Url::parse(&format!("{}/", self.upload_base_url))
            .map_err(|e| StorageError::InvalidConfig(format!("invalid upload_base_url: {e}")))?;
        let session_url = upload_base
            .join(&raw_location)
            .map_err(|e| StorageError::Transport(format!("invalid resumable Location URL: {e}")))?
            .to_string();

        let chunk_size = self.resumable_chunk_bytes.max(256 * 1024);
        let mut offset = 0usize;

        while offset < total {
            let end = (offset + chunk_size).min(total);
            let chunk = &bytes[offset..end];
            let is_final = end == total;
            let content_range = format!("bytes {offset}-{}/{total}", end - 1);

            let chunk_res = self
                .drive_send(|client, token| {
                    let mut headers = HeaderMap::new();
                    if let Ok(v) = HeaderValue::from_str(content_type) {
                        headers.insert(reqwest::header::CONTENT_TYPE, v);
                    }
                    if let Ok(v) = HeaderValue::from_str(&content_range) {
                        headers.insert(reqwest::header::CONTENT_RANGE, v);
                    }
                    headers.insert(
                        reqwest::header::ACCEPT,
                        HeaderValue::from_static("application/json"),
                    );
                    client
                        .put(&session_url)
                        .bearer_auth(token)
                        .headers(headers)
                        .body(chunk.to_vec())
                })
                .await?;

            let status = chunk_res.status();
            if status == StatusCode::PRECONDITION_FAILED {
                return Err(StorageError::PreconditionFailed {
                    key: file_name.to_string(),
                });
            }

            if status.as_u16() == 308 {
                let range_hdr = chunk_res
                    .headers()
                    .get(reqwest::header::RANGE)
                    .and_then(|v| v.to_str().ok())
                    .map(ToString::to_string);
                let _ = chunk_res.bytes().await;

                if let Some(range_end) = parse_resumable_range_end(range_hdr.as_deref()) {
                    let next_offset = range_end + 1;
                    if next_offset <= offset || next_offset >= total {
                        return Err(StorageError::Transport(format!(
                            "Google Drive resumable upload returned invalid Range '{range_hdr:?}' at offset {offset}/{total}"
                        )));
                    }
                    offset = next_offset;
                    continue;
                }
                if !is_final {
                    offset = end;
                    continue;
                }
                return Err(StorageError::Transport(format!(
                    "Google Drive resumable upload final chunk for '{file_name}' returned 308 without valid Range"
                )));
            }

            if status.is_success() {
                return chunk_res.json().await.map_err(|e| {
                    StorageError::Serialization(format!(
                        "invalid Google Drive resumable completion JSON: {e}"
                    ))
                });
            }

            let body = chunk_res.text().await.unwrap_or_default();
            return Err(StorageError::Transport(format!(
                "Google Drive resumable chunk ({offset}-{}/{total}) for '{file_name}' failed (HTTP {}): {}",
                end - 1,
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }

        Err(StorageError::Transport(format!(
            "Google Drive resumable upload for '{file_name}' ended without completion response"
        )))
    }
}

#[async_trait::async_trait]
impl ObjectStore for GoogleDriveObjectStore {
    fn kind(&self) -> RemoteKind {
        RemoteKind::GDrive
    }

    fn supports_conditional_put(&self) -> bool {
        false
    }

    async fn verify(&self) -> StorageResult<VerifyReport> {
        let start = Instant::now();
        if let Err(err) = self.ensure_access_token().await {
            return Ok(VerifyReport {
                ok: false,
                kind: RemoteKind::GDrive,
                latency_ms: start.elapsed().as_millis() as u64,
                supports_conditional_put: false,
                details: Some(err.to_string()),
            });
        }

        let about_url = format!(
            "{}/about?fields=user(emailAddress),storageQuota(limit,usage,usageInDrive,usageInDriveTrash)",
            self.api_base_url
        );
        let res = match self
            .drive_send(|client, token| {
                client
                    .get(&about_url)
                    .bearer_auth(token)
                    .header(reqwest::header::ACCEPT, "application/json")
            })
            .await
        {
            Ok(r) => r,
            Err(err) => {
                return Ok(VerifyReport {
                    ok: false,
                    kind: RemoteKind::GDrive,
                    latency_ms: start.elapsed().as_millis() as u64,
                    supports_conditional_put: false,
                    details: Some(err.to_string()),
                });
            }
        };

        let status = res.status();
        let mut email_note = String::new();
        if status.is_success() {
            if let Ok(about) = res.json::<DriveAboutResponse>().await {
                if let Some(email) = about.user.and_then(|u| u.email_address) {
                    email_note = format!(" ({email})");
                }
            }
        } else if status == StatusCode::UNAUTHORIZED {
            let body = res.text().await.unwrap_or_default();
            return Ok(VerifyReport {
                ok: false,
                kind: RemoteKind::GDrive,
                latency_ms: start.elapsed().as_millis() as u64,
                supports_conditional_put: false,
                details: Some(format!(
                    "Google Drive authentication failed (HTTP 401): {}",
                    sanitize_error_snippet(&body)
                )),
            });
        } else if !(self.space == GdriveSpace::AppDataFolder
            && (status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND))
        {
            let body = res.text().await.unwrap_or_default();
            return Ok(VerifyReport {
                ok: false,
                kind: RemoteKind::GDrive,
                latency_ms: start.elapsed().as_millis() as u64,
                supports_conditional_put: false,
                details: Some(format!(
                    "Google Drive about check failed (HTTP {}): {}",
                    status.as_u16(),
                    sanitize_error_snippet(&body)
                )),
            });
        }

        // Verify folder / space reachability
        if let (GdriveSpace::Drive, Some(ref folder_id)) = (self.space, &self.root_folder_id) {
            let folder_url = format!(
                "{}/files/{folder_id}?fields=id,name,mimeType,trashed",
                self.api_base_url
            );
            let f_res = self
                .drive_send(|client, token| {
                    client
                        .get(&folder_url)
                        .bearer_auth(token)
                        .header(reqwest::header::ACCEPT, "application/json")
                })
                .await?;
            if !f_res.status().is_success() {
                return Ok(VerifyReport {
                    ok: false,
                    kind: RemoteKind::GDrive,
                    latency_ms: start.elapsed().as_millis() as u64,
                    supports_conditional_put: false,
                    details: Some(format!(
                        "Google Drive folder '{folder_id}' is not accessible (HTTP {}).",
                        f_res.status().as_u16()
                    )),
                });
            }
            if let Ok(meta) = f_res.json::<DriveFileMeta>().await {
                if meta.trashed == Some(true) {
                    return Ok(VerifyReport {
                        ok: false,
                        kind: RemoteKind::GDrive,
                        latency_ms: start.elapsed().as_millis() as u64,
                        supports_conditional_put: false,
                        details: Some(format!("Google Drive folder '{folder_id}' is in trash.")),
                    });
                }
            }
        } else if let Err(err) = self
            .list_files_by_query("trashed = false", 1, "id,name", false)
            .await
        {
            return Ok(VerifyReport {
                ok: false,
                kind: RemoteKind::GDrive,
                latency_ms: start.elapsed().as_millis() as u64,
                supports_conditional_put: false,
                details: Some(err.to_string()),
            });
        }

        Ok(VerifyReport {
            ok: true,
            kind: RemoteKind::GDrive,
            latency_ms: start.elapsed().as_millis() as u64,
            supports_conditional_put: false,
            details: Some(format!("Google Drive{email_note} is reachable.")),
        })
    }

    async fn get(&self, key: &str) -> StorageResult<Option<ObjectPayload>> {
        let (dir_segments, file_name) = split_object_key(key)?;
        let Some(parent_id) = self.resolve_folder_path(&dir_segments, false).await? else {
            return Ok(None);
        };
        let files = self.find_files_in_folder(&parent_id, &file_name, false).await?;
        let Some(target) = files.into_iter().next() else {
            return Ok(None);
        };

        let url = format!("{}/files/{}?alt=media", self.api_base_url, target.id);
        let res = self
            .drive_send(|client, token| client.get(&url).bearer_auth(token))
            .await?;
        let status = res.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::Transport(format!(
                "Google Drive GET '{key}' failed (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }

        let content_type = res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string)
            .or(target.mime_type.clone());
        let bytes = res
            .bytes()
            .await
            .map_err(|e| StorageError::Transport(format!("failed reading Drive GET body: {e}")))?
            .to_vec();

        Ok(Some(ObjectPayload {
            bytes,
            etag: extract_etag(&target),
            content_type,
            last_modified: target.modified_time,
        }))
    }

    async fn get_range(
        &self,
        key: &str,
        offset: u64,
        length: u64,
    ) -> StorageResult<Option<Vec<u8>>> {
        let (dir_segments, file_name) = split_object_key(key)?;
        let Some(parent_id) = self.resolve_folder_path(&dir_segments, false).await? else {
            return Ok(None);
        };
        let files = self
            .find_files_in_folder(&parent_id, &file_name, false)
            .await?;
        let Some(target) = files.into_iter().next() else {
            return Ok(None);
        };

        if length == 0 {
            return Ok(Some(Vec::new()));
        }

        let range_val = format_http_range_header(offset, length)?;
        let url = format!("{}/files/{}?alt=media", self.api_base_url, target.id);
        let res = self
            .drive_send(|client, token| {
                client
                    .get(&url)
                    .bearer_auth(token)
                    .header(reqwest::header::RANGE, &range_val)
            })
            .await?;
        let status = res.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::Auth(format!(
                "Google Drive GET range '{key}' denied (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::QuotaOrRateLimit(format!(
                "Google Drive GET range '{key}' rate limited (HTTP 429): {}",
                sanitize_error_snippet(&body)
            )));
        }
        if status == StatusCode::PARTIAL_CONTENT {
            let bytes = res
                .bytes()
                .await
                .map_err(|e| {
                    StorageError::Transport(format!("failed reading Drive GET range body: {e}"))
                })?
                .to_vec();
            return Ok(Some(bytes));
        }
        if status == StatusCode::OK {
            let full_bytes = res.bytes().await.map_err(|e| {
                StorageError::Transport(format!("failed reading Drive GET full body: {e}"))
            })?;
            return Ok(Some(slice_range_bytes(&full_bytes, offset, length)?));
        }
        let body = res.text().await.unwrap_or_default();
        Err(StorageError::Transport(format!(
            "Google Drive GET range '{key}' failed (HTTP {}): {}",
            status.as_u16(),
            sanitize_error_snippet(&body)
        )))
    }

    async fn put(&self, key: &str, bytes: Vec<u8>, opts: PutOptions) -> StorageResult<PutReceipt> {
        let norm = normalize_object_key(key)?;
        let (dir_segments, file_name) = split_object_key(&norm)?;
        let parent_id = self
            .resolve_folder_path(&dir_segments, true)
            .await?
            .ok_or_else(|| {
                StorageError::Transport(format!(
                    "failed to resolve Google Drive parent folder for '{norm}'"
                ))
            })?;

        let existing_files = self.find_files_in_folder(&parent_id, &file_name, false).await?;
        let existing = existing_files.into_iter().next();

        if opts.if_none_match && existing.is_some() {
            return Err(StorageError::PreconditionFailed { key: norm });
        }
        if let Some(ref expected_etag) = opts.if_match {
            match existing.as_ref().and_then(extract_etag) {
                Some(ref cur) if cur == expected_etag => {}
                _ => return Err(StorageError::PreconditionFailed { key: norm }),
            }
        }

        let content_type = opts
            .content_type
            .as_deref()
            .unwrap_or("application/octet-stream");
        let bytes_written = bytes.len() as u64;
        let created = existing.is_none();
        let existing_id = existing.as_ref().map(|f| f.id.as_str());

        let saved = if bytes.len() > self.resumable_threshold_bytes {
            self.upload_resumable(&parent_id, &file_name, existing_id, &bytes, content_type)
                .await?
        } else {
            self.upload_small(&parent_id, &file_name, existing_id, &bytes, content_type)
                .await?
        };

        Ok(PutReceipt {
            key: norm,
            etag: extract_etag(&saved),
            bytes_written,
            created,
        })
    }

    async fn exists(&self, key: &str) -> StorageResult<bool> {
        let (dir_segments, file_name) = split_object_key(key)?;
        let Some(parent_id) = self.resolve_folder_path(&dir_segments, false).await? else {
            return Ok(false);
        };
        let files = self.find_files_in_folder(&parent_id, &file_name, false).await?;
        Ok(!files.is_empty())
    }

    async fn list_prefix(&self, prefix: &str) -> StorageResult<Vec<ObjectMeta>> {
        let norm_prefix = normalize_prefix(prefix)?;
        let start_segments: Vec<String> = if norm_prefix.is_empty() {
            Vec::new()
        } else if norm_prefix.ends_with('/') {
            norm_prefix
                .trim_end_matches('/')
                .split('/')
                .map(ToString::to_string)
                .collect()
        } else {
            let mut parts: Vec<String> = norm_prefix.split('/').map(ToString::to_string).collect();
            parts.pop();
            parts
        };

        let Some(start_folder_id) = self.resolve_folder_path(&start_segments, false).await? else {
            return Ok(Vec::new());
        };

        let start_rel_prefix = start_segments.join("/");
        let mut results: BTreeMap<String, ObjectMeta> = BTreeMap::new();
        let mut queue: VecDeque<(String, String)> = VecDeque::new();
        queue.push_back((start_folder_id, start_rel_prefix));

        while let Some((folder_id, rel_dir)) = queue.pop_front() {
            let q = format!(
                "'{}' in parents and trashed = false",
                escape_drive_query_value(&folder_id)
            );
            let children = self
                .list_files_by_query(&q, 100, DRIVE_FILE_FIELDS, true)
                .await?;

            for child in children {
                let child_key = if rel_dir.is_empty() {
                    child.name.clone()
                } else {
                    format!("{rel_dir}/{}", child.name)
                };

                if child.mime_type.as_deref() == Some(GOOGLE_DRIVE_FOLDER_MIME_TYPE) {
                    // Cache discovered folder IDs along the way (keep newest duplicate first)!
                    self.folder_id_cache
                        .write()
                        .await
                        .entry(format!("{folder_id}\0{}", child.name))
                        .or_insert_with(|| child.id.clone());

                    let dir_prefix = format!("{child_key}/");
                    if norm_prefix.is_empty()
                        || dir_prefix.starts_with(&norm_prefix)
                        || norm_prefix.starts_with(&dir_prefix)
                    {
                        queue.push_back((child.id, child_key));
                    }
                } else if child_key.starts_with(&norm_prefix) {
                    // `list_files_by_query` orders by `modifiedTime desc` (newest first); keep
                    // the first/newest duplicate so `list_prefix()` matches `get()`.
                    let size_bytes = parse_json_u64(child.size.as_ref()).unwrap_or(0);
                    let etag = extract_etag(&child);
                    results.entry(child_key.clone()).or_insert(ObjectMeta {
                        key: child_key,
                        size_bytes,
                        etag,
                        last_modified: child.modified_time,
                    });
                }
            }
        }

        Ok(results.into_values().collect())
    }

    async fn delete(&self, key: &str) -> StorageResult<()> {
        let (dir_segments, file_name) = split_object_key(key)?;
        let Some(parent_id) = self.resolve_folder_path(&dir_segments, false).await? else {
            return Ok(());
        };
        let files = self.find_files_in_folder(&parent_id, &file_name, true).await?;
        for file in files {
            let url = format!("{}/files/{}", self.api_base_url, file.id);
            let res = self
                .drive_send(|client, token| client.delete(&url).bearer_auth(token))
                .await?;
            let status = res.status();
            if status == StatusCode::NOT_FOUND || status.is_success() {
                continue;
            }
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::Transport(format!(
                "Google Drive DELETE '{key}' failed (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }
        Ok(())
    }

    async fn storage_quota(&self) -> StorageResult<Option<ProviderStorageQuota>> {
        let about_url = format!(
            "{}/about?fields=storageQuota(limit,usage,usageInDrive,usageInDriveTrash)",
            self.api_base_url
        );
        let res = self
            .drive_send(|client, token| {
                client
                    .get(&about_url)
                    .bearer_auth(token)
                    .header(reqwest::header::ACCEPT, "application/json")
            })
            .await?;

        if !res.status().is_success() {
            let _ = res.bytes().await;
            return Ok(None);
        }

        let about: DriveAboutResponse = res.json().await.map_err(|e| {
            StorageError::Serialization(format!("invalid Google Drive about JSON: {e}"))
        })?;
        Ok(parse_gdrive_storage_quota(about.storage_quota.as_ref()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_15gib_30tb_and_unlimited_gdrive_quotas() {
        let q15 = parse_gdrive_storage_quota(Some(&DriveAboutStorageQuota {
            limit: Some(serde_json::json!("16106127360")),
            usage: Some(serde_json::json!("2000000000")),
            usage_in_drive: Some(serde_json::json!("1500000000")),
            usage_in_drive_trash: Some(serde_json::json!("1000")),
        }))
        .unwrap();
        assert!(!q15.unlimited);
        assert_eq!(q15.total_bytes, Some(16_106_127_360));
        assert_eq!(q15.used_bytes, Some(2_000_000_000));
        assert_eq!(q15.free_bytes, Some(14_106_127_360));
        assert_eq!(q15.trashed_bytes, Some(1_000));
        assert_eq!(q15.source, "gdrive-about");

        let q30tb = parse_gdrive_storage_quota(Some(&DriveAboutStorageQuota {
            limit: Some(serde_json::json!("32985348833280")),
            usage: Some(serde_json::json!("1099511627776")),
            usage_in_drive: None,
            usage_in_drive_trash: Some(serde_json::json!(0)),
        }))
        .unwrap();
        assert!(!q30tb.unlimited);
        assert_eq!(q30tb.total_bytes, Some(32_985_348_833_280));
        assert_eq!(q30tb.used_bytes, Some(1_099_511_627_776));
        assert_eq!(q30tb.free_bytes, Some(31_885_837_205_504));

        let qunlim = parse_gdrive_storage_quota(Some(&DriveAboutStorageQuota {
            limit: None,
            usage: Some(serde_json::json!("500000000000")),
            usage_in_drive: None,
            usage_in_drive_trash: None,
        }))
        .unwrap();
        assert!(qunlim.unlimited);
        assert_eq!(qunlim.total_bytes, None);
        assert_eq!(qunlim.used_bytes, Some(500_000_000_000));
    }

    #[test]
    fn escapes_drive_query_backslashes_and_quotes() {
        assert_eq!(
            escape_drive_query_value(r"alice's\vault"),
            r"alice\'s\\vault"
        );
    }
}
