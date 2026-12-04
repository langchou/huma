//! 100% pure-Rust AWS Signature Version 4 (`AWS4-HMAC-SHA256`) [`ObjectStore`] supporting
//! AWS S3, Cloudflare R2 (S3 API), Aliyun OSS, and MinIO over `reqwest`.

use crate::stores::{
    build_http_client, compute_retry_delay, format_http_range_header, is_transient_status,
    normalize_object_key, normalize_prefix, sanitize_error_snippet, slice_range_bytes,
    unescape_xml_entities,
};
use crate::{
    ObjectMeta, ObjectPayload, ObjectStore, PutOptions, PutReceipt, RemoteKind, StorageError,
    StorageResult, VerifyReport,
};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, StatusCode};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::time::Instant;
use url::Url;

type HmacSha256 = Hmac<Sha256>;

/// Configuration for [`S3ObjectStore`] (AWS S3, Cloudflare R2, Aliyun OSS, MinIO).
#[derive(Clone)]
pub struct S3Config {
    pub kind: RemoteKind,
    pub bucket: String,
    pub prefix: String,
    pub region: String,
    pub endpoint: Option<String>,
    /// When `true`, sends requests to `{endpoint}/{bucket}/{key}`; when `false`, uses
    /// virtual-hosted style `{scheme}://{bucket}.{host}/{key}`.
    pub path_style: bool,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    pub max_retries: usize,
    pub retry_base_delay_ms: u64,
}

impl fmt::Debug for S3Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Config")
            .field("kind", &self.kind)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("region", &self.region)
            .field("endpoint", &self.endpoint)
            .field("path_style", &self.path_style)
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field("max_retries", &self.max_retries)
            .finish()
    }
}

impl S3Config {
    pub fn new(
        kind: RemoteKind,
        bucket: impl Into<String>,
        region: impl Into<String>,
        access_key_id: impl Into<String>,
        secret_access_key: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            bucket: bucket.into(),
            prefix: String::new(),
            region: region.into(),
            endpoint: None,
            path_style: false,
            access_key_id: access_key_id.into(),
            secret_access_key: secret_access_key.into(),
            session_token: None,
            max_retries: 4,
            retry_base_delay_ms: 200,
        }
    }
}

/// Output of AWS Signature Version 4 request signing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsV4SignedHeaders {
    pub authorization: String,
    pub amz_date: String,
    pub payload_sha256: String,
    pub signed_headers: String,
    pub canonical_request: String,
}

/// Percent-encodes bytes according to AWS SigV4 `UriEncode` rules (unreserved: `A-Z a-z 0-9 - _ . ~`).
pub fn aws_uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved || (!encode_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts keys of any size");
    mac.update(data);
    let result = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    out
}

fn sha256_hex_bytes(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Computes an AWS Signature Version 4 (`AWS4-HMAC-SHA256`) signature for an S3-compatible request.
#[allow(clippy::too_many_arguments)]
pub fn sign_aws_v4_request(
    method: &str,
    canonical_uri: &str,
    query_params: &[(String, String)],
    extra_headers: &BTreeMap<String, String>,
    host: &str,
    payload: &[u8],
    access_key_id: &str,
    secret_access_key: &str,
    session_token: Option<&str>,
    region: &str,
    service: &str,
    timestamp: DateTime<Utc>,
) -> AwsV4SignedHeaders {
    let amz_date = timestamp.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = timestamp.format("%Y%m%d").to_string();
    let payload_sha256 = sha256_hex_bytes(payload);

    // Canonical query string sorted lexicographically by (encoded_key, encoded_val)
    let mut encoded_query: Vec<(String, String)> = query_params
        .iter()
        .map(|(k, v)| (aws_uri_encode(k, true), aws_uri_encode(v, true)))
        .collect();
    encoded_query.sort();
    let canonical_query = encoded_query
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");

    // Canonical headers (sorted lowercase)
    let mut headers = BTreeMap::new();
    headers.insert("host".to_string(), host.trim().to_string());
    headers.insert(
        "x-amz-content-sha256".to_string(),
        payload_sha256.clone(),
    );
    headers.insert("x-amz-date".to_string(), amz_date.clone());
    if let Some(tok) = session_token {
        headers.insert("x-amz-security-token".to_string(), tok.trim().to_string());
    }
    for (k, v) in extra_headers {
        let lower = k.trim().to_ascii_lowercase();
        let norm_val = v.split_whitespace().collect::<Vec<_>>().join(" ");
        headers.insert(lower, norm_val);
    }

    let mut canonical_headers = String::new();
    let mut signed_header_names = Vec::with_capacity(headers.len());
    for (k, v) in &headers {
        canonical_headers.push_str(k);
        canonical_headers.push(':');
        canonical_headers.push_str(v);
        canonical_headers.push('\n');
        signed_header_names.push(k.as_str());
    }
    let signed_headers = signed_header_names.join(";");

    let canonical_request = format!(
        "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_sha256}"
    );
    let canonical_request_hash = sha256_hex_bytes(canonical_request.as_bytes());

    let credential_scope = format!("{date_stamp}/{region}/{service}/aws4_request");
    let string_to_sign =
        format!("AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{canonical_request_hash}");

    let k_secret = format!("AWS4{secret_access_key}");
    let k_date = hmac_sha256(k_secret.as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={access_key_id}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );

    AwsV4SignedHeaders {
        authorization,
        amz_date,
        payload_sha256,
        signed_headers,
        canonical_request,
    }
}

/// Pure-Rust S3-compatible [`ObjectStore`] (AWS S3, Cloudflare R2, Aliyun OSS, MinIO).
#[derive(Debug, Clone)]
pub struct S3ObjectStore {
    config: S3Config,
    endpoint_url: Url,
    client: reqwest::Client,
}

impl S3ObjectStore {
    pub fn new(mut config: S3Config) -> StorageResult<Self> {
        config.bucket = config.bucket.trim().to_string();
        if config.bucket.is_empty() {
            return Err(StorageError::InvalidConfig(
                "S3 bucket name cannot be empty".to_string(),
            ));
        }
        if config.access_key_id.trim().is_empty() || config.secret_access_key.trim().is_empty() {
            return Err(StorageError::InvalidConfig(
                "S3 access_key_id and secret_access_key are required".to_string(),
            ));
        }
        config.prefix = config.prefix.trim_matches('/').to_string();
        if config.region.trim().is_empty() {
            config.region = match config.kind {
                RemoteKind::CfR2 => "auto".to_string(),
                RemoteKind::Oss => "cn-hangzhou".to_string(),
                _ => "us-east-1".to_string(),
            };
        }

        let raw_endpoint = match config.endpoint.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            Some(ep) => ep.to_string(),
            None => match config.kind {
                RemoteKind::S3 => format!("https://s3.{}.amazonaws.com", config.region),
                RemoteKind::Oss => format!("https://oss-{}.aliyuncs.com", config.region),
                RemoteKind::CfR2 => {
                    return Err(StorageError::InvalidConfig(
                        "Cloudflare R2 requires an explicit endpoint or account_id".to_string(),
                    ));
                }
                _ => format!("https://s3.{}.amazonaws.com", config.region),
            },
        };

        let endpoint_url = Url::parse(&raw_endpoint).map_err(|e| {
            StorageError::InvalidConfig(format!("invalid S3 endpoint URL '{raw_endpoint}': {e}"))
        })?;
        if endpoint_url.host_str().is_none() {
            return Err(StorageError::InvalidConfig(format!(
                "S3 endpoint URL '{raw_endpoint}' is missing host"
            )));
        }

        let client = build_http_client()?;
        Ok(Self {
            config,
            endpoint_url,
            client,
        })
    }

    pub fn config(&self) -> &S3Config {
        &self.config
    }

    fn full_key(&self, key: &str) -> StorageResult<String> {
        let norm = normalize_object_key(key)?;
        if self.config.prefix.is_empty() {
            Ok(norm)
        } else {
            Ok(format!("{}/{norm}", self.config.prefix))
        }
    }

    fn full_prefix(&self, prefix: &str) -> StorageResult<String> {
        let norm = normalize_prefix(prefix)?;
        if self.config.prefix.is_empty() {
            Ok(norm)
        } else if norm.is_empty() {
            Ok(format!("{}/", self.config.prefix))
        } else {
            Ok(format!("{}/{norm}", self.config.prefix))
        }
    }

    fn strip_bucket_prefix(&self, full_key: &str) -> Option<String> {
        if self.config.prefix.is_empty() {
            Some(full_key.to_string())
        } else {
            let expected = format!("{}/", self.config.prefix);
            full_key.strip_prefix(&expected).map(ToString::to_string)
        }
    }

    /// Resolves `(request_url, host_header, canonical_uri)` for either path-style or virtual-hosted S3.
    fn resolve_target(
        &self,
        object_full_key: Option<&str>,
        query_params: &[(String, String)],
    ) -> StorageResult<(String, String, String)> {
        let scheme = self.endpoint_url.scheme();
        let ep_host = self
            .endpoint_url
            .host_str()
            .ok_or_else(|| StorageError::InvalidConfig("missing S3 endpoint host".to_string()))?;
        let port = self.endpoint_url.port();
        let is_default_port = matches!((scheme, port), ("http", Some(80)) | ("https", Some(443)) | (_, None));
        let base_path = self.endpoint_url.path().trim_end_matches('/');

        let (host_only, canonical_uri) = if self.config.path_style {
            let encoded_bucket = aws_uri_encode(&self.config.bucket, true);
            let uri = match object_full_key {
                Some(k) if !k.is_empty() => {
                    format!("{base_path}/{encoded_bucket}/{}", aws_uri_encode(k, false))
                }
                _ => format!("{base_path}/{encoded_bucket}"),
            };
            (ep_host.to_string(), uri)
        } else {
            let vhost = format!("{}.{ep_host}", self.config.bucket);
            let uri = match object_full_key {
                Some(k) if !k.is_empty() => {
                    format!("{base_path}/{}", aws_uri_encode(k, false))
                }
                _ => {
                    if base_path.is_empty() {
                        "/".to_string()
                    } else {
                        base_path.to_string()
                    }
                }
            };
            (vhost, uri)
        };

        let host_header = if is_default_port {
            host_only
        } else {
            format!("{host_only}:{}", port.unwrap())
        };

        let mut encoded_query: Vec<(String, String)> = query_params
            .iter()
            .map(|(k, v)| (aws_uri_encode(k, true), aws_uri_encode(v, true)))
            .collect();
        encoded_query.sort();
        let query_str = encoded_query
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");

        let url = if query_str.is_empty() {
            format!("{scheme}://{host_header}{canonical_uri}")
        } else {
            format!("{scheme}://{host_header}{canonical_uri}?{query_str}")
        };

        Ok((url, host_header, canonical_uri))
    }

    async fn send_signed(
        &self,
        method: Method,
        object_full_key: Option<&str>,
        query_params: &[(String, String)],
        extra_headers: &BTreeMap<String, String>,
        body: &[u8],
    ) -> StorageResult<reqwest::Response> {
        let (url, host_header, canonical_uri) = self.resolve_target(object_full_key, query_params)?;

        for attempt in 0..=self.config.max_retries {
            let signed = sign_aws_v4_request(
                method.as_str(),
                &canonical_uri,
                query_params,
                extra_headers,
                &host_header,
                body,
                &self.config.access_key_id,
                &self.config.secret_access_key,
                self.config.session_token.as_deref(),
                &self.config.region,
                "s3",
                Utc::now(),
            );

            let mut header_map = HeaderMap::new();
            header_map.insert(
                HeaderName::from_static("x-amz-date"),
                HeaderValue::from_str(&signed.amz_date)
                    .map_err(|e| StorageError::Transport(e.to_string()))?,
            );
            header_map.insert(
                HeaderName::from_static("x-amz-content-sha256"),
                HeaderValue::from_str(&signed.payload_sha256)
                    .map_err(|e| StorageError::Transport(e.to_string()))?,
            );
            header_map.insert(
                reqwest::header::AUTHORIZATION,
                HeaderValue::from_str(&signed.authorization)
                    .map_err(|e| StorageError::Transport(e.to_string()))?,
            );
            if let Some(ref tok) = self.config.session_token {
                header_map.insert(
                    HeaderName::from_static("x-amz-security-token"),
                    HeaderValue::from_str(tok)
                        .map_err(|e| StorageError::Transport(e.to_string()))?,
                );
            }
            for (k, v) in extra_headers {
                let name = HeaderName::from_bytes(k.as_bytes())
                    .map_err(|e| StorageError::InvalidConfig(format!("invalid header '{k}': {e}")))?;
                let val = HeaderValue::from_str(v)
                    .map_err(|e| StorageError::InvalidConfig(format!("invalid header value: {e}")))?;
                header_map.insert(name, val);
            }

            let req = self
                .client
                .request(method.clone(), &url)
                .headers(header_map)
                .body(body.to_vec());

            let res = match req.send().await {
                Ok(r) => r,
                Err(err) => {
                    if attempt < self.config.max_retries {
                        let delay = compute_retry_delay(attempt, self.config.retry_base_delay_ms, None);
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                    return Err(StorageError::Transport(format!(
                        "S3 {} request to '{}' failed: {err}",
                        method, self.config.bucket
                    )));
                }
            };

            let status = res.status();
            if is_transient_status(status) && attempt < self.config.max_retries {
                let retry_after = res
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .map(ToString::to_string);
                let _ = res.bytes().await;
                let delay = compute_retry_delay(
                    attempt,
                    self.config.retry_base_delay_ms,
                    retry_after.as_deref(),
                );
                tokio::time::sleep(delay).await;
                continue;
            }

            return Ok(res);
        }

        Err(StorageError::Transport(
            "S3 request exceeded maximum retry attempts".to_string(),
        ))
    }

    async fn list_objects_v2_page(
        &self,
        full_prefix: &str,
        max_keys: Option<u32>,
        continuation_token: Option<&str>,
    ) -> StorageResult<ListObjectsV2Page> {
        let mut query = vec![("list-type".to_string(), "2".to_string())];
        if !full_prefix.is_empty() {
            query.push(("prefix".to_string(), full_prefix.to_string()));
        }
        if let Some(mk) = max_keys {
            query.push(("max-keys".to_string(), mk.to_string()));
        }
        if let Some(tok) = continuation_token {
            query.push(("continuation-token".to_string(), tok.to_string()));
        }

        let res = self
            .send_signed(Method::GET, None, &query, &BTreeMap::new(), b"")
            .await?;
        let status = res.status();
        let body = res
            .text()
            .await
            .map_err(|e| StorageError::Transport(format!("failed reading S3 list body: {e}")))?;

        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(StorageError::Auth(format!(
                "S3 ListObjectsV2 denied (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(StorageError::QuotaOrRateLimit(format!(
                "S3 ListObjectsV2 rate limited (HTTP 429): {}",
                sanitize_error_snippet(&body)
            )));
        }
        if !status.is_success() {
            return Err(StorageError::Transport(format!(
                "S3 ListObjectsV2 failed (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }

        Ok(parse_list_objects_v2_xml(&body))
    }
}

#[derive(Debug, Default)]
struct ListObjectsV2Page {
    items: Vec<ObjectMeta>,
    is_truncated: bool,
    next_continuation_token: Option<String>,
}

fn extract_xml_tag_text<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(&xml[start..end])
}

fn parse_list_objects_v2_xml(xml: &str) -> ListObjectsV2Page {
    let mut page = ListObjectsV2Page {
        is_truncated: extract_xml_tag_text(xml, "IsTruncated")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true")),
        next_continuation_token: extract_xml_tag_text(xml, "NextContinuationToken")
            .map(|v| unescape_xml_entities(v.trim()))
            .filter(|s| !s.is_empty()),
        items: Vec::new(),
    };

    let mut rest = xml;
    while let Some(start) = rest.find("<Contents>") {
        let after_open = &rest[start + "<Contents>".len()..];
        let Some(end) = after_open.find("</Contents>") else {
            break;
        };
        let block = &after_open[..end];
        rest = &after_open[end + "</Contents>".len()..];

        let Some(raw_key) = extract_xml_tag_text(block, "Key") else {
            continue;
        };
        let key = unescape_xml_entities(raw_key.trim());
        let size_bytes = extract_xml_tag_text(block, "Size")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let etag = extract_xml_tag_text(block, "ETag")
            .map(|s| unescape_xml_entities(s.trim()))
            .filter(|s| !s.is_empty());
        let last_modified = extract_xml_tag_text(block, "LastModified")
            .map(|s| unescape_xml_entities(s.trim()))
            .filter(|s| !s.is_empty());

        page.items.push(ObjectMeta {
            key,
            size_bytes,
            etag,
            last_modified,
        });
    }

    page
}

#[async_trait::async_trait]
impl ObjectStore for S3ObjectStore {
    fn kind(&self) -> RemoteKind {
        self.config.kind
    }

    fn supports_conditional_put(&self) -> bool {
        true
    }

    async fn verify(&self) -> StorageResult<VerifyReport> {
        let start = Instant::now();
        let full_prefix = self.full_prefix("")?;
        match self.list_objects_v2_page(&full_prefix, Some(1), None).await {
            Ok(_) => Ok(VerifyReport {
                ok: true,
                kind: self.config.kind,
                latency_ms: start.elapsed().as_millis() as u64,
                supports_conditional_put: true,
                details: Some(format!(
                    "S3 bucket '{}' ({}) is reachable.",
                    self.config.bucket, self.endpoint_url
                )),
            }),
            Err(err) => Ok(VerifyReport {
                ok: false,
                kind: self.config.kind,
                latency_ms: start.elapsed().as_millis() as u64,
                supports_conditional_put: true,
                details: Some(err.to_string()),
            }),
        }
    }

    async fn get(&self, key: &str) -> StorageResult<Option<ObjectPayload>> {
        let norm = normalize_object_key(key)?;
        let full = self.full_key(&norm)?;
        let res = self
            .send_signed(Method::GET, Some(&full), &[], &BTreeMap::new(), b"")
            .await?;
        let status = res.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::Auth(format!(
                "S3 GET '{norm}' denied (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::QuotaOrRateLimit(format!(
                "S3 GET '{norm}' rate limited (HTTP 429): {}",
                sanitize_error_snippet(&body)
            )));
        }
        if !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::Transport(format!(
                "S3 GET '{norm}' failed (HTTP {}): {}",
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
            .map_err(|e| StorageError::Transport(format!("failed reading S3 GET body: {e}")))?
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
        let full = self.full_key(&norm)?;
        let range_val = format_http_range_header(offset, length)?;
        let mut extra_headers = BTreeMap::new();
        extra_headers.insert("range".to_string(), range_val);

        let res = self
            .send_signed(Method::GET, Some(&full), &[], &extra_headers, b"")
            .await?;
        let status = res.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::Auth(format!(
                "S3 GET range '{norm}' denied (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::QuotaOrRateLimit(format!(
                "S3 GET range '{norm}' rate limited (HTTP 429): {}",
                sanitize_error_snippet(&body)
            )));
        }
        if status == StatusCode::PARTIAL_CONTENT {
            let bytes = res
                .bytes()
                .await
                .map_err(|e| {
                    StorageError::Transport(format!("failed reading S3 GET range body: {e}"))
                })?
                .to_vec();
            return Ok(Some(bytes));
        }
        if status == StatusCode::OK {
            let full_bytes = res
                .bytes()
                .await
                .map_err(|e| {
                    StorageError::Transport(format!("failed reading S3 GET full body: {e}"))
                })?;
            return Ok(Some(slice_range_bytes(&full_bytes, offset, length)?));
        }
        let body = res.text().await.unwrap_or_default();
        Err(StorageError::Transport(format!(
            "S3 GET range '{norm}' failed (HTTP {}): {}",
            status.as_u16(),
            sanitize_error_snippet(&body)
        )))
    }

    async fn put(&self, key: &str, bytes: Vec<u8>, opts: PutOptions) -> StorageResult<PutReceipt> {
        let norm = normalize_object_key(key)?;
        let full = self.full_key(&norm)?;

        let mut extra_headers = BTreeMap::new();
        extra_headers.insert(
            "content-type".to_string(),
            opts.content_type
                .unwrap_or_else(|| "application/octet-stream".to_string()),
        );
        if opts.if_none_match {
            extra_headers.insert("if-none-match".to_string(), "*".to_string());
        }
        if let Some(ref etag) = opts.if_match {
            extra_headers.insert("if-match".to_string(), etag.clone());
        }
        for (k, v) in &opts.metadata {
            let safe_k = k.trim().to_ascii_lowercase();
            if !safe_k.is_empty() {
                extra_headers.insert(format!("x-amz-meta-{safe_k}"), v.clone());
            }
        }

        let bytes_written = bytes.len() as u64;
        let res = self
            .send_signed(Method::PUT, Some(&full), &[], &extra_headers, &bytes)
            .await?;
        let status = res.status();
        if status == StatusCode::PRECONDITION_FAILED || status == StatusCode::CONFLICT {
            return Err(StorageError::PreconditionFailed { key: norm });
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::Auth(format!(
                "S3 PUT '{norm}' denied (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::QuotaOrRateLimit(format!(
                "S3 PUT '{norm}' rate limited (HTTP 429): {}",
                sanitize_error_snippet(&body)
            )));
        }
        if !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::Transport(format!(
                "S3 PUT '{norm}' failed (HTTP {}): {}",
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
            created: true,
        })
    }

    async fn exists(&self, key: &str) -> StorageResult<bool> {
        let norm = normalize_object_key(key)?;
        let full = self.full_key(&norm)?;
        let res = self
            .send_signed(Method::HEAD, Some(&full), &[], &BTreeMap::new(), b"")
            .await?;
        let status = res.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(StorageError::Auth(format!(
                "S3 HEAD '{norm}' denied (HTTP {})",
                status.as_u16()
            )));
        }
        if status.is_success() {
            return Ok(true);
        }
        Err(StorageError::Transport(format!(
            "S3 HEAD '{norm}' failed (HTTP {})",
            status.as_u16()
        )))
    }

    async fn list_prefix(&self, prefix: &str) -> StorageResult<Vec<ObjectMeta>> {
        let norm_prefix = normalize_prefix(prefix)?;
        let full_prefix = self.full_prefix(&norm_prefix)?;
        let mut results = Vec::new();
        let mut continuation: Option<String> = None;
        let mut seen_tokens: HashSet<String> = HashSet::new();

        loop {
            let page = self
                .list_objects_v2_page(&full_prefix, None, continuation.as_deref())
                .await?;
            for mut item in page.items {
                if let Some(rel) = self.strip_bucket_prefix(&item.key) {
                    if rel.starts_with(&norm_prefix) {
                        item.key = rel;
                        results.push(item);
                    }
                }
            }

            if !page.is_truncated {
                break;
            }
            let Some(next_tok) = page.next_continuation_token else {
                break;
            };
            if !seen_tokens.insert(next_tok.clone()) {
                break;
            }
            continuation = Some(next_tok);
        }

        results.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(results)
    }

    async fn delete(&self, key: &str) -> StorageResult<()> {
        let norm = normalize_object_key(key)?;
        let full = self.full_key(&norm)?;
        let res = self
            .send_signed(Method::DELETE, Some(&full), &[], &BTreeMap::new(), b"")
            .await?;
        let status = res.status();
        if status == StatusCode::NOT_FOUND || status.is_success() {
            return Ok(());
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            let body = res.text().await.unwrap_or_default();
            return Err(StorageError::Auth(format!(
                "S3 DELETE '{norm}' denied (HTTP {}): {}",
                status.as_u16(),
                sanitize_error_snippet(&body)
            )));
        }
        let body = res.text().await.unwrap_or_default();
        Err(StorageError::Transport(format!(
            "S3 DELETE '{norm}' failed (HTTP {}): {}",
            status.as_u16(),
            sanitize_error_snippet(&body)
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn matches_aws_official_sigv4_get_object_test_vector() {
        // Official AWS SigV4 documentation example: GET /test.txt on examplebucket.s3.amazonaws.com
        // Date: 20130524T000000Z, Region: us-east-1, Service: s3
        let ts = Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap();
        let mut extra = BTreeMap::new();
        extra.insert("range".to_string(), "bytes=0-9".to_string());

        let signed = sign_aws_v4_request(
            "GET",
            "/test.txt",
            &[],
            &extra,
            "examplebucket.s3.amazonaws.com",
            b"",
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            None,
            "us-east-1",
            "s3",
            ts,
        );

        assert_eq!(signed.amz_date, "20130524T000000Z");
        assert_eq!(
            signed.payload_sha256,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            signed.authorization,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    #[test]
    fn parses_list_objects_v2_xml_with_entities_and_pagination() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>my-bucket</Name>
  <IsTruncated>true</IsTruncated>
  <NextContinuationToken>tok&amp;2</NextContinuationToken>
  <Contents>
    <Key>v2/objects/packs/ab/abc&amp;1.hpack</Key>
    <LastModified>2026-12-03T10:00:00.000Z</LastModified>
    <ETag>&quot;deadbeef&quot;</ETag>
    <Size>4096</Size>
  </Contents>
</ListBucketResult>"#;

        let page = parse_list_objects_v2_xml(xml);
        assert!(page.is_truncated);
        assert_eq!(page.next_continuation_token.as_deref(), Some("tok&2"));
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].key, "v2/objects/packs/ab/abc&1.hpack");
        assert_eq!(page.items[0].size_bytes, 4096);
        assert_eq!(page.items[0].etag.as_deref(), Some("\"deadbeef\""));
    }
}
