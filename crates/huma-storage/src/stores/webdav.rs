//! 100% pure-Rust HTTP/WebDAV [`ObjectStore`] over `reqwest` supporting Basic & Bearer auth,
//! recursive `MKCOL` parent directory creation, conditional `PUT` (`If-None-Match` & `If-Match`),
//! `GET`/`HEAD`/`DELETE`, and `PROPFIND` (`Depth: infinity` with automatic `Depth: 1` BFS fallback).

use crate::stores::{
    build_http_client, compute_retry_delay, format_http_range_header, is_transient_status,
    normalize_object_key, normalize_prefix, percent_decode_path, sanitize_error_snippet,
    slice_range_bytes, unescape_xml_entities,
};
use crate::{
    ObjectMeta, ObjectPayload, ObjectStore, PutOptions, PutReceipt, RemoteKind, StorageError,
    StorageResult, VerifyReport,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, StatusCode};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fmt;
use std::time::Instant;
use tokio::sync::RwLock;
use url::Url;

const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:">
  <d:prop>
    <d:resourcetype/>
    <d:getcontentlength/>
    <d:getetag/>
    <d:getlastmodified/>
  </d:prop>
</d:propfind>"#;

/// Configuration for [`WebdavObjectStore`].
#[derive(Clone)]
pub struct WebdavConfig {
    pub base_url: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub bearer_token: Option<String>,
    pub max_retries: usize,
    pub retry_base_delay_ms: u64,
}

impl fmt::Debug for WebdavConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebdavConfig")
            .field("base_url", &self.base_url)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "<redacted>"),
            )
            .field("max_retries", &self.max_retries)
            .finish()
    }
}

impl WebdavConfig {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            username: None,
            password: None,
            bearer_token: None,
            max_retries: 4,
            retry_base_delay_ms: 200,
        }
    }
}

/// Pure-Rust WebDAV [`ObjectStore`].
#[derive(Debug)]
pub struct WebdavObjectStore {
    base_url: String,
    base_path: String,
    auth_header: Option<String>,
    max_retries: usize,
    retry_base_delay_ms: u64,
    client: reqwest::Client,
    created_dirs: RwLock<HashSet<String>>,
}

impl WebdavObjectStore {
    pub fn new(config: WebdavConfig) -> StorageResult<Self> {
        let raw_base = config.base_url.trim().trim_end_matches('/');
        let parsed = Url::parse(raw_base).map_err(|e| {
            StorageError::InvalidConfig(format!("invalid WebDAV base URL '{raw_base}': {e}"))
        })?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(StorageError::InvalidConfig(format!(
                "WebDAV base URL must use http:// or https://, got '{raw_base}'"
            )));
        }

        let auth_header = if let Some(tok) = config
            .bearer_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(format!("Bearer {tok}"))
        } else if config.username.is_some() || config.password.is_some() {
            let user = config.username.as_deref().unwrap_or("");
            let pass = config.password.as_deref().unwrap_or("");
            Some(format!(
                "Basic {}",
                BASE64_STANDARD.encode(format!("{user}:{pass}"))
            ))
        } else {
            None
        };

        let base_url = parsed.as_str().trim_end_matches('/').to_string();
        let base_path = percent_decode_path(parsed.path())
            .trim_end_matches('/')
            .to_string();
        let client = build_http_client()?;

        Ok(Self {
            base_url,
            base_path,
            auth_header,
            max_retries: config.max_retries,
            retry_base_delay_ms: config.retry_base_delay_ms,
            client,
            created_dirs: RwLock::new(HashSet::new()),
        })
    }

    fn encode_segment(seg: &str) -> String {
        let mut out = String::with_capacity(seg.len());
        for &b in seg.as_bytes() {
            let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
            if unreserved {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }

    fn object_url(&self, normalized_key: &str) -> String {
        let trimmed = normalized_key.trim_matches('/');
        if trimmed.is_empty() {
            return self.base_url.clone();
        }
        let encoded = trimmed
            .split('/')
            .filter(|s| !s.is_empty())
            .map(Self::encode_segment)
            .collect::<Vec<_>>()
            .join("/");
        format!("{}/{encoded}", self.base_url)
    }

    fn build_headers(&self, extra: &[(&str, &str)]) -> StorageResult<HeaderMap> {
        let mut map = HeaderMap::new();
        if let Some(ref auth) = self.auth_header {
            map.insert(
                reqwest::header::AUTHORIZATION,
                HeaderValue::from_str(auth)
                    .map_err(|e| StorageError::InvalidConfig(format!("invalid auth header: {e}")))?,
            );
        }
        for (k, v) in extra {
            let name = HeaderName::from_bytes(k.as_bytes())
                .map_err(|e| StorageError::InvalidConfig(format!("invalid header '{k}': {e}")))?;
            let val = HeaderValue::from_str(v)
                .map_err(|e| StorageError::InvalidConfig(format!("invalid header value: {e}")))?;
            map.insert(name, val);
        }
        Ok(map)
    }

    async fn send_with_retry(
        &self,
        method: Method,
        url: &str,
        extra_headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> StorageResult<reqwest::Response> {
        let headers = self.build_headers(extra_headers)?;
        for attempt in 0..=self.max_retries {
            let mut req = self.client.request(method.clone(), url).headers(headers.clone());
            if let Some(b) = body {
                req = req.body(b.to_vec());
            }

            let res = match req.send().await {
                Ok(r) => r,
                Err(err) => {
                    if attempt < self.max_retries {
                        let delay = compute_retry_delay(attempt, self.retry_base_delay_ms, None);
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                    return Err(StorageError::Transport(format!(
                        "WebDAV {method} '{url}' failed: {err}"
                    )));
                }
            };

            let status = res.status();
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
                continue;
            }

            return Ok(res);
        }

        Err(StorageError::Transport(
            "WebDAV request exceeded maximum retry attempts".to_string(),
        ))
    }

    async fn dir_exists_via_propfind(&self, dir_url: &str) -> bool {
        matches!(
            self.propfind_url(dir_url, "0").await,
            Ok(Some(entries)) if entries.iter().any(|e| e.is_collection)
        )
    }

    async fn ensure_parent_dirs(&self, normalized_key: &str) -> StorageResult<()> {
        let segments: Vec<&str> = normalized_key
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        // Only issue MKCOL for relative child directories below `self.base_url`; never
        // MKCOL the mount root itself (servers commonly return 403/405 on mount roots).
        let mut dir_urls = Vec::with_capacity(segments.len().saturating_sub(1));
        let mut acc = self.base_url.clone();
        for seg in segments.iter().take(segments.len().saturating_sub(1)) {
            acc = format!("{acc}/{}", Self::encode_segment(seg));
            dir_urls.push(acc.clone());
        }

        let mkcol = Method::from_bytes(b"MKCOL").expect("MKCOL is valid HTTP method");

        for dir_url in dir_urls {
            if self.created_dirs.read().await.contains(&dir_url) {
                continue;
            }
            let res = self
                .send_with_retry(mkcol.clone(), &dir_url, &[], None)
                .await?;
            let status = res.status();
            if matches!(status.as_u16(), 200 | 201 | 204 | 301 | 302 | 405) {
                let _ = res.bytes().await;
                self.created_dirs.write().await.insert(dir_url);
                continue;
            }
            if status == StatusCode::UNAUTHORIZED {
                return Err(StorageError::Auth(format!(
                    "WebDAV MKCOL '{dir_url}' denied (HTTP 401)"
                )));
            }
            if status == StatusCode::FORBIDDEN {
                let _ = res.bytes().await;
                // Some WebDAV servers (Nextcloud, Apache, Jianguoyun) return 403 on MKCOL
                // for an already-existing ancestor collection; verify via PROPFIND Depth: 0.
                if self.dir_exists_via_propfind(&dir_url).await {
                    self.created_dirs.write().await.insert(dir_url);
                    continue;
                }
                return Err(StorageError::Auth(format!(
                    "WebDAV MKCOL '{dir_url}' denied (HTTP 403)"
                )));
            }
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::Transport(format!(
                "WebDAV MKCOL '{dir_url}' failed (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }
        Ok(())
    }

    fn href_to_relative_key(&self, href: &str) -> Option<String> {
        let path_part = if href.starts_with("http://") || href.starts_with("https://") {
            Url::parse(href).ok()?.path().to_string()
        } else {
            href.to_string()
        };
        let decoded = percent_decode_path(&path_part);
        let decoded_trimmed = decoded.trim_end_matches('/');
        let base_trimmed = self.base_path.trim_end_matches('/');

        if base_trimmed.is_empty() {
            let rel = decoded_trimmed.trim_start_matches('/');
            return Some(rel.to_string());
        }

        if decoded_trimmed == base_trimmed {
            return Some(String::new());
        }

        let prefix_slash = format!("{base_trimmed}/");
        decoded_trimmed
            .strip_prefix(&prefix_slash)
            .map(ToString::to_string)
    }

    async fn propfind_url(
        &self,
        url: &str,
        depth: &str,
    ) -> StorageResult<Option<Vec<PropfindEntry>>> {
        let propfind = Method::from_bytes(b"PROPFIND").expect("PROPFIND is valid HTTP method");
        let res = self
            .send_with_retry(
                propfind,
                url,
                &[
                    ("Depth", depth),
                    ("Content-Type", "application/xml; charset=utf-8"),
                ],
                Some(PROPFIND_BODY.as_bytes()),
            )
            .await?;

        let status = res.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status == StatusCode::UNAUTHORIZED {
            return Err(StorageError::Auth(format!(
                "WebDAV PROPFIND '{url}' unauthorized (HTTP 401)"
            )));
        }
        if status == StatusCode::FORBIDDEN && depth == "infinity" {
            // Caller will retry using Depth: 1 BFS
            return Err(StorageError::Unsupported(
                "WebDAV server forbids PROPFIND Depth: infinity".to_string(),
            ));
        }
        if status == StatusCode::FORBIDDEN {
            return Err(StorageError::Auth(format!(
                "WebDAV PROPFIND '{url}' forbidden (HTTP 403)"
            )));
        }
        if status.as_u16() != 207 && !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::Transport(format!(
                "WebDAV PROPFIND '{url}' failed (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }

        let xml = res.text().await.map_err(|e| {
            StorageError::Transport(format!("failed reading WebDAV PROPFIND body: {e}"))
        })?;
        Ok(Some(parse_propfind_multistatus(&xml)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PropfindEntry {
    href: String,
    is_collection: bool,
    size_bytes: u64,
    etag: Option<String>,
    last_modified: Option<String>,
}

/// Finds the inner XML slice of the first element whose local name matches `local_name`
/// (ignoring any namespace prefix such as `d:`, `D:`, `DAV:`, etc.).
fn find_xml_element_inner<'a>(xml: &'a str, local_name: &str) -> Option<(&'a str, &'a str)> {
    let bytes = xml.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let lt_rel = xml[i..].find('<')?;
        let lt = i + lt_rel;
        if xml[lt..].starts_with("<!--") {
            let end_comment = xml[lt + 4..].find("-->").map(|p| lt + 4 + p + 3)?;
            i = end_comment;
            continue;
        }
        if xml[lt..].starts_with("</") || xml[lt..].starts_with("<?") || xml[lt..].starts_with("<!")
        {
            i = lt + 1;
            continue;
        }
        let gt_rel = xml[lt + 1..].find('>')?;
        let gt = lt + 1 + gt_rel;
        let tag_header = xml[lt + 1..gt].trim();
        let self_closing = tag_header.ends_with('/');
        let raw_name = tag_header
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        let tag_local = raw_name.rsplit(':').next().unwrap_or(raw_name);

        if tag_local.eq_ignore_ascii_case(local_name) {
            if self_closing {
                return Some(("", &xml[gt + 1..]));
            }
            // Find matching closing tag </...local_name>
            let content_start = gt + 1;
            let mut search = content_start;
            while let Some(close_rel) = xml[search..].find("</") {
                let close_lt = search + close_rel;
                let close_gt_rel = xml[close_lt + 2..].find('>')?;
                let close_gt = close_lt + 2 + close_gt_rel;
                let close_name = xml[close_lt + 2..close_gt].trim();
                let close_local = close_name.rsplit(':').next().unwrap_or(close_name);
                if close_local.eq_ignore_ascii_case(local_name) {
                    return Some((&xml[content_start..close_lt], &xml[close_gt + 1..]));
                }
                search = close_gt + 1;
            }
            return None;
        }

        i = gt + 1;
    }
    None
}

fn parse_propfind_multistatus(xml: &str) -> Vec<PropfindEntry> {
    let mut entries = Vec::new();
    let mut rest = xml;

    while let Some((resp_inner, after)) = find_xml_element_inner(rest, "response") {
        rest = after;
        let Some((raw_href, _)) = find_xml_element_inner(resp_inner, "href") else {
            continue;
        };
        let href = unescape_xml_entities(raw_href.trim());
        let is_collection = find_xml_element_inner(resp_inner, "resourcetype")
            .is_some_and(|(rt_inner, _)| find_xml_element_inner(rt_inner, "collection").is_some())
            || href.ends_with('/');

        let size_bytes = find_xml_element_inner(resp_inner, "getcontentlength")
            .and_then(|(v, _)| v.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let etag = find_xml_element_inner(resp_inner, "getetag")
            .map(|(v, _)| unescape_xml_entities(v.trim()))
            .filter(|s| !s.is_empty());
        let last_modified = find_xml_element_inner(resp_inner, "getlastmodified")
            .map(|(v, _)| unescape_xml_entities(v.trim()))
            .filter(|s| !s.is_empty());

        entries.push(PropfindEntry {
            href,
            is_collection,
            size_bytes,
            etag,
            last_modified,
        });
    }

    entries
}

#[async_trait::async_trait]
impl ObjectStore for WebdavObjectStore {
    fn kind(&self) -> RemoteKind {
        RemoteKind::WebDav
    }

    fn supports_conditional_put(&self) -> bool {
        true
    }

    async fn verify(&self) -> StorageResult<VerifyReport> {
        let start = Instant::now();
        let propfind = Method::from_bytes(b"PROPFIND").expect("PROPFIND is valid");
        let res = match self
            .send_with_retry(propfind, &self.base_url, &[("Depth", "0")], None)
            .await
        {
            Ok(r) => r,
            Err(err) => {
                return Ok(VerifyReport {
                    ok: false,
                    kind: RemoteKind::WebDav,
                    latency_ms: start.elapsed().as_millis() as u64,
                    supports_conditional_put: true,
                    details: Some(err.to_string()),
                });
            }
        };

        let status = res.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Ok(VerifyReport {
                ok: false,
                kind: RemoteKind::WebDav,
                latency_ms: start.elapsed().as_millis() as u64,
                supports_conditional_put: true,
                details: Some(format!(
                    "WebDAV authentication failed at '{}' (HTTP {}).",
                    self.base_url,
                    status.as_u16()
                )),
            });
        }
        if status.as_u16() == 207 || status.is_success() {
            return Ok(VerifyReport {
                ok: true,
                kind: RemoteKind::WebDav,
                latency_ms: start.elapsed().as_millis() as u64,
                supports_conditional_put: true,
                details: Some(format!("WebDAV endpoint '{}' is reachable.", self.base_url)),
            });
        }
        if status == StatusCode::NOT_FOUND {
            let mkcol = Method::from_bytes(b"MKCOL").expect("MKCOL is valid");
            let mk = self
                .send_with_retry(mkcol, &self.base_url, &[], None)
                .await?;
            if mk.status().is_success() || mk.status() == StatusCode::METHOD_NOT_ALLOWED {
                self.created_dirs.write().await.insert(self.base_url.clone());
                return Ok(VerifyReport {
                    ok: true,
                    kind: RemoteKind::WebDav,
                    latency_ms: start.elapsed().as_millis() as u64,
                    supports_conditional_put: true,
                    details: Some(format!(
                        "WebDAV directory '{}' initialized.",
                        self.base_url
                    )),
                });
            }
            return Ok(VerifyReport {
                ok: false,
                kind: RemoteKind::WebDav,
                latency_ms: start.elapsed().as_millis() as u64,
                supports_conditional_put: true,
                details: Some(format!(
                    "WebDAV directory '{}' missing and MKCOL returned HTTP {}.",
                    self.base_url,
                    mk.status().as_u16()
                )),
            });
        }

        // Fallback OPTIONS check
        let opt = self
            .send_with_retry(Method::OPTIONS, &self.base_url, &[], None)
            .await?;
        Ok(VerifyReport {
            ok: opt.status().is_success(),
            kind: RemoteKind::WebDav,
            latency_ms: start.elapsed().as_millis() as u64,
            supports_conditional_put: true,
            details: Some(format!(
                "WebDAV OPTIONS '{}' returned HTTP {}.",
                self.base_url,
                opt.status().as_u16()
            )),
        })
    }

    async fn get(&self, key: &str) -> StorageResult<Option<ObjectPayload>> {
        let norm = normalize_object_key(key)?;
        let url = self.object_url(&norm);
        let res = self.send_with_retry(Method::GET, &url, &[], None).await?;
        let status = res.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(StorageError::Auth(format!(
                "WebDAV GET '{norm}' denied (HTTP {})",
                status.as_u16()
            )));
        }
        if !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::Transport(format!(
                "WebDAV GET '{norm}' failed (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }

        let etag = res
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        let content_type = res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        let last_modified = res
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        let bytes = res
            .bytes()
            .await
            .map_err(|e| StorageError::Transport(format!("failed reading WebDAV body: {e}")))?
            .to_vec();

        Ok(Some(ObjectPayload {
            bytes,
            etag,
            content_type,
            last_modified,
        }))
    }

    async fn get_range(
        &self,
        key: &str,
        offset: u64,
        length: u64,
    ) -> StorageResult<Option<Vec<u8>>> {
        let norm = normalize_object_key(key)?;
        if length == 0 {
            return if self.exists(&norm).await? {
                Ok(Some(Vec::new()))
            } else {
                Ok(None)
            };
        }
        let url = self.object_url(&norm);
        let range_val = format_http_range_header(offset, length)?;
        let res = self
            .send_with_retry(Method::GET, &url, &[("Range", range_val.as_str())], None)
            .await?;
        let status = res.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(StorageError::Auth(format!(
                "WebDAV GET range '{norm}' denied (HTTP {})",
                status.as_u16()
            )));
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::QuotaOrRateLimit(format!(
                "WebDAV GET range '{norm}' rate limited (HTTP 429): {}",
                sanitize_error_snippet(&body)
            )));
        }
        if status == StatusCode::PARTIAL_CONTENT {
            let bytes = res
                .bytes()
                .await
                .map_err(|e| {
                    StorageError::Transport(format!("failed reading WebDAV range body: {e}"))
                })?
                .to_vec();
            return Ok(Some(bytes));
        }
        if status == StatusCode::OK {
            let full_bytes = res
                .bytes()
                .await
                .map_err(|e| {
                    StorageError::Transport(format!("failed reading WebDAV full body: {e}"))
                })?;
            return Ok(Some(slice_range_bytes(&full_bytes, offset, length)?));
        }
        let body = res.text().await.unwrap_or_default();
        Err(StorageError::Transport(format!(
            "WebDAV GET range '{norm}' failed (HTTP {}): {}",
            status.as_u16(),
            sanitize_error_snippet(&body)
        )))
    }

    async fn put(&self, key: &str, bytes: Vec<u8>, opts: PutOptions) -> StorageResult<PutReceipt> {
        let norm = normalize_object_key(key)?;
        let url = self.object_url(&norm);
        let content_type = opts
            .content_type
            .as_deref()
            .unwrap_or("application/octet-stream");

        let mut extra: Vec<(&str, &str)> = vec![("Content-Type", content_type)];
        if opts.if_none_match {
            extra.push(("If-None-Match", "*"));
        }
        if let Some(ref etag) = opts.if_match {
            extra.push(("If-Match", etag.as_str()));
        }

        let bytes_written = bytes.len() as u64;
        let mut res = self
            .send_with_retry(Method::PUT, &url, &extra, Some(&bytes))
            .await?;

        if res.status() == StatusCode::CONFLICT || res.status() == StatusCode::NOT_FOUND {
            let _ = res.bytes().await;
            self.ensure_parent_dirs(&norm).await?;
            res = self
                .send_with_retry(Method::PUT, &url, &extra, Some(&bytes))
                .await?;
        }

        let status = res.status();
        if status == StatusCode::PRECONDITION_FAILED {
            return Err(StorageError::PreconditionFailed { key: norm });
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(StorageError::Auth(format!(
                "WebDAV PUT '{norm}' denied (HTTP {})",
                status.as_u16()
            )));
        }
        if !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::Transport(format!(
                "WebDAV PUT '{norm}' failed (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }

        let etag = res
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);

        Ok(PutReceipt {
            key: norm,
            etag,
            bytes_written,
            created: status == StatusCode::CREATED,
        })
    }

    async fn exists(&self, key: &str) -> StorageResult<bool> {
        let norm = normalize_object_key(key)?;
        let url = self.object_url(&norm);
        let res = self.send_with_retry(Method::HEAD, &url, &[], None).await?;
        let status = res.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        if status.is_success() {
            return Ok(true);
        }
        if status == StatusCode::METHOD_NOT_ALLOWED {
            return Ok(self.get(&norm).await?.is_some());
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(StorageError::Auth(format!(
                "WebDAV HEAD '{norm}' denied (HTTP {})",
                status.as_u16()
            )));
        }
        Err(StorageError::Transport(format!(
            "WebDAV HEAD '{norm}' failed (HTTP {})",
            status.as_u16()
        )))
    }

    async fn list_prefix(&self, prefix: &str) -> StorageResult<Vec<ObjectMeta>> {
        let norm_prefix = normalize_prefix(prefix)?;
        // Determine starting collection directory for PROPFIND
        let start_dir_key = if norm_prefix.is_empty() {
            String::new()
        } else if norm_prefix.ends_with('/') {
            norm_prefix.trim_end_matches('/').to_string()
        } else {
            match norm_prefix.rsplit_once('/') {
                Some((parent, _)) => parent.to_string(),
                None => String::new(),
            }
        };

        let start_url = self.object_url(&start_dir_key);
        let mut results: BTreeMap<String, ObjectMeta> = BTreeMap::new();

        // Try Depth: infinity first (single RTT when supported), fall back to Depth: 1 BFS on 403.
        match self.propfind_url(&start_url, "infinity").await {
            Ok(None) => return Ok(Vec::new()),
            Ok(Some(entries)) => {
                for entry in entries {
                    if entry.is_collection {
                        continue;
                    }
                    if let Some(rel) = self.href_to_relative_key(&entry.href) {
                        if !rel.is_empty() && rel.starts_with(&norm_prefix) {
                            results.insert(
                                rel.clone(),
                                ObjectMeta {
                                    key: rel,
                                    size_bytes: entry.size_bytes,
                                    etag: entry.etag,
                                    last_modified: entry.last_modified,
                                },
                            );
                        }
                    }
                }
                return Ok(results.into_values().collect());
            }
            Err(StorageError::Unsupported(_)) => {
                // Fall through to Depth: 1 BFS
            }
            Err(err) => return Err(err),
        }

        let mut queue: VecDeque<String> = VecDeque::new();
        let mut visited_dirs: HashSet<String> = HashSet::new();
        visited_dirs.insert(start_dir_key.clone());
        queue.push_back(start_dir_key);

        while let Some(dir_key) = queue.pop_front() {
            let dir_url = self.object_url(&dir_key);
            let Some(entries) = self.propfind_url(&dir_url, "1").await? else {
                continue;
            };
            for entry in entries {
                let Some(rel) = self.href_to_relative_key(&entry.href) else {
                    continue;
                };
                if entry.is_collection {
                    if rel != dir_key
                        && !rel.is_empty()
                        && (rel.starts_with(&norm_prefix)
                            || norm_prefix.starts_with(&format!("{rel}/")))
                        && visited_dirs.insert(rel.clone())
                    {
                        queue.push_back(rel);
                    }
                } else if !rel.is_empty() && rel.starts_with(&norm_prefix) {
                    results.insert(
                        rel.clone(),
                        ObjectMeta {
                            key: rel,
                            size_bytes: entry.size_bytes,
                            etag: entry.etag,
                            last_modified: entry.last_modified,
                        },
                    );
                }
            }
        }

        Ok(results.into_values().collect())
    }

    async fn delete(&self, key: &str) -> StorageResult<()> {
        let norm = normalize_object_key(key)?;
        let url = self.object_url(&norm);
        let res = self.send_with_retry(Method::DELETE, &url, &[], None).await?;
        let status = res.status();
        if status == StatusCode::NOT_FOUND || status.is_success() {
            return Ok(());
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(StorageError::Auth(format!(
                "WebDAV DELETE '{norm}' denied (HTTP {})",
                status.as_u16()
            )));
        }
        let body = res.text().await.unwrap_or_default();
        Err(StorageError::Transport(format!(
            "WebDAV DELETE '{norm}' failed (HTTP {}): {}",
            status.as_u16(),
            sanitize_error_snippet(&body)
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_namespaced_and_default_webdav_propfind_xml() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/dav/v2/</D:href>
    <D:propstat>
      <D:prop>
        <D:resourcetype><D:collection/></D:resourcetype>
      </D:prop>
    </D:propstat>
  </D:response>
  <D:response>
    <D:href>/dav/v2/vault.json</D:href>
    <D:propstat>
      <D:prop>
        <D:resourcetype/>
        <D:getcontentlength>128</D:getcontentlength>
        <D:getetag>&quot;abc123&quot;</D:getetag>
        <D:getlastmodified>Thu, 03 Dec 2026 10:00:00 GMT</D:getlastmodified>
      </D:prop>
    </D:propstat>
  </D:response>
</D:multistatus>"#;

        let entries = parse_propfind_multistatus(xml);
        assert_eq!(entries.len(), 2);
        assert!(entries[0].is_collection);
        assert!(!entries[1].is_collection);
        assert_eq!(entries[1].href, "/dav/v2/vault.json");
        assert_eq!(entries[1].size_bytes, 128);
        assert_eq!(entries[1].etag.as_deref(), Some("\"abc123\""));
    }
}
