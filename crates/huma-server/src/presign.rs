//! Pure-Rust AWS Signature Version 4 (`AWS4-HMAC-SHA256`) Query-String Presigner.
//!
//! Works with AWS S3, Cloudflare R2, MinIO, and Aliyun OSS with ZERO external SDKs so heavy
//! `.hpack` / `.hchk` payloads stream directly between Huma Desktop and enterprise object storage.

use crate::error::{ServerError, ServerResult};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use huma_core::ids::{ContentHash, OrgId, ProjectId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::env;
use std::fmt;
use url::Url;

type HmacSha256 = Hmac<Sha256>;

/// Default presigned URL TTL (15 minutes = 900 seconds).
pub const DEFAULT_PRESIGN_TTL_SECS: u64 = 900;
/// Maximum AWS SigV4 presigned URL TTL (7 days = 604,800 seconds).
pub const MAX_PRESIGN_TTL_SECS: u64 = 604_800;

/// Configuration for minting SigV4 presigned PUT/GET URLs against enterprise S3/R2/MinIO/OSS.
#[derive(Clone)]
pub struct S3PresignConfig {
    pub bucket: String,
    pub region: String,
    pub endpoint: Option<String>,
    pub prefix: String,
    /// When `true`, signs `{endpoint}/{bucket}/{key}` (required for MinIO / custom paths).
    /// When `false`, signs virtual-hosted `{scheme}://{bucket}.{host}/{key}`.
    pub path_style: bool,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    pub default_ttl_secs: u64,
}

impl fmt::Debug for S3PresignConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3PresignConfig")
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("endpoint", &self.endpoint)
            .field("prefix", &self.prefix)
            .field("path_style", &self.path_style)
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .field("default_ttl_secs", &self.default_ttl_secs)
            .finish()
    }
}

impl Default for S3PresignConfig {
    fn default() -> Self {
        Self {
            bucket: "huma-enterprise-objects".to_string(),
            region: "us-east-1".to_string(),
            endpoint: None,
            prefix: String::new(),
            path_style: false,
            access_key_id: "HUMA_DEV_ACCESS_KEY".to_string(),
            secret_access_key: "HUMA_DEV_SECRET_KEY".to_string(),
            session_token: None,
            default_ttl_secs: DEFAULT_PRESIGN_TTL_SECS,
        }
    }
}

impl S3PresignConfig {
    /// Loads S3 presigner configuration from `HUMA_SERVER_S3_*` environment variables.
    pub fn from_env() -> ServerResult<Self> {
        let mut cfg = Self::default();

        if let Ok(v) = env::var("HUMA_SERVER_S3_BUCKET") {
            if !v.trim().is_empty() {
                cfg.bucket = v.trim().to_string();
            }
        }
        if let Ok(v) = env::var("HUMA_SERVER_S3_REGION") {
            if !v.trim().is_empty() {
                cfg.region = v.trim().to_string();
            }
        }
        if let Ok(v) = env::var("HUMA_SERVER_S3_ENDPOINT") {
            let t = v.trim();
            if !t.is_empty() {
                cfg.endpoint = Some(t.to_string());
            }
        }
        if let Ok(v) = env::var("HUMA_SERVER_S3_PREFIX") {
            cfg.prefix = v.trim().trim_matches('/').to_string();
        }
        if let Ok(v) = env::var("HUMA_SERVER_S3_PATH_STYLE") {
            let lower = v.trim().to_ascii_lowercase();
            cfg.path_style = matches!(lower.as_str(), "1" | "true" | "yes" | "on");
        }
        if let Ok(v) = env::var("HUMA_SERVER_S3_ACCESS_KEY_ID") {
            if !v.trim().is_empty() {
                cfg.access_key_id = v.trim().to_string();
            }
        }
        if let Ok(v) = env::var("HUMA_SERVER_S3_SECRET_ACCESS_KEY") {
            if !v.trim().is_empty() {
                cfg.secret_access_key = v.trim().to_string();
            }
        }
        if let Ok(v) = env::var("HUMA_SERVER_S3_SESSION_TOKEN") {
            let t = v.trim();
            if !t.is_empty() {
                cfg.session_token = Some(t.to_string());
            }
        }
        if let Ok(v) = env::var("HUMA_SERVER_S3_PRESIGN_TTL_SECS") {
            let ttl = v.trim().parse::<u64>().map_err(|e| {
                ServerError::Config(format!("invalid HUMA_SERVER_S3_PRESIGN_TTL_SECS '{v}': {e}"))
            })?;
            cfg.default_ttl_secs = ttl.clamp(1, MAX_PRESIGN_TTL_SECS);
        }

        Ok(cfg)
    }
}

/// Direction of a presigned object operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresignDirection {
    Put,
    Get,
}

impl PresignDirection {
    pub const fn http_method(self) -> &'static str {
        match self {
            Self::Put => "PUT",
            Self::Get => "GET",
        }
    }
}

/// Immutable CAS object kind hosted on the enterprise S3/R2/MinIO/OSS data plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    Pack,
    Chunk,
}

impl ObjectKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pack => "pack",
            Self::Chunk => "chunk",
        }
    }

    pub const fn dir_name(self) -> &'static str {
        match self {
            Self::Pack => "packs",
            Self::Chunk => "chunks",
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Pack => "hpack",
            Self::Chunk => "hchk",
        }
    }
}

impl std::str::FromStr for ObjectKind {
    type Err = ServerError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "pack" => Ok(Self::Pack),
            "chunk" => Ok(Self::Chunk),
            other => Err(ServerError::BadRequest(format!(
                "unknown object kind '{other}': expected 'pack' or 'chunk'"
            ))),
        }
    }
}

/// Single object entry requested in `POST /v2/objects/presign`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresignObjectItem {
    pub kind: ObjectKind,
    pub hash: ContentHash,
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

/// Batch request body for `POST /v2/objects/presign`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresignRequest {
    #[serde(default)]
    pub org_id: Option<OrgId>,
    pub project_id: ProjectId,
    pub direction: PresignDirection,
    pub objects: Vec<PresignObjectItem>,
    #[serde(default)]
    pub expires_in_secs: Option<u64>,
}

/// Per-object result returned by `POST /v2/objects/presign`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresignedObjectResult {
    pub kind: ObjectKind,
    pub hash: ContentHash,
    pub object_key: String,
    pub already_present: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
}

/// Response body returned by `POST /v2/objects/presign`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresignResponse {
    pub org_id: OrgId,
    pub project_id: ProjectId,
    pub direction: PresignDirection,
    pub expires_in_secs: u64,
    pub items: Vec<PresignedObjectResult>,
    pub deduped_count: usize,
}

/// Pure-Rust AWS Signature Version 4 Query-String Presigner.
#[derive(Debug, Clone)]
pub struct PresignSigner {
    config: S3PresignConfig,
    endpoint_url: Url,
}

impl PresignSigner {
    pub fn new(mut config: S3PresignConfig) -> ServerResult<Self> {
        config.bucket = config.bucket.trim().to_string();
        if config.bucket.is_empty() {
            return Err(ServerError::Config(
                "S3 presign bucket name cannot be empty".to_string(),
            ));
        }
        if config.access_key_id.trim().is_empty() || config.secret_access_key.trim().is_empty() {
            return Err(ServerError::Config(
                "S3 presign access_key_id and secret_access_key are required".to_string(),
            ));
        }
        config.prefix = config.prefix.trim().trim_matches('/').to_string();
        if config.region.trim().is_empty() {
            config.region = "us-east-1".to_string();
        }
        config.default_ttl_secs = config.default_ttl_secs.clamp(1, MAX_PRESIGN_TTL_SECS);

        let raw_endpoint = config
            .endpoint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("https://s3.{}.amazonaws.com", config.region));

        let endpoint_url = Url::parse(&raw_endpoint).map_err(|e| {
            ServerError::Config(format!("invalid S3 endpoint URL '{raw_endpoint}': {e}"))
        })?;
        if endpoint_url.host_str().is_none() {
            return Err(ServerError::Config(format!(
                "S3 endpoint URL '{raw_endpoint}' is missing host"
            )));
        }

        Ok(Self {
            config,
            endpoint_url,
        })
    }

    pub fn default_ttl_secs(&self) -> u64 {
        self.config.default_ttl_secs
    }

    /// Computes the canonical sharded object key inside the enterprise bucket:
    /// `[<prefix>/]orgs/<orgId>/v2/objects/<packs|chunks>/<hash[0..2]>/<hash>.<hpack|hchk>`.
    pub fn object_key_for(&self, org_id: &OrgId, kind: ObjectKind, hash: &ContentHash) -> String {
        let rel = format!(
            "orgs/{}/v2/objects/{}/{}/{}.{}",
            org_id.as_str(),
            kind.dir_name(),
            hash.prefix2(),
            hash.as_str(),
            kind.extension()
        );
        if self.config.prefix.is_empty() {
            rel
        } else {
            format!("{}/{rel}", self.config.prefix)
        }
    }

    /// Mints a short-lived AWS SigV4 query-string presigned URL for `object_key`.
    pub fn presign(
        &self,
        direction: PresignDirection,
        object_key: &str,
        expires_in_secs: Option<u64>,
    ) -> ServerResult<String> {
        let ttl = expires_in_secs
            .unwrap_or(self.config.default_ttl_secs)
            .clamp(1, MAX_PRESIGN_TTL_SECS);
        self.presign_at(direction, object_key, ttl, Utc::now())
    }

    /// Deterministic SigV4 query-string presigner accepting an explicit timestamp (ideal for testing).
    pub fn presign_at(
        &self,
        direction: PresignDirection,
        object_key: &str,
        expires_in_secs: u64,
        timestamp: DateTime<Utc>,
    ) -> ServerResult<String> {
        let clean_key = object_key.trim_start_matches('/');
        if clean_key.is_empty() {
            return Err(ServerError::BadRequest(
                "presign object key cannot be empty".to_string(),
            ));
        }
        let ttl = expires_in_secs.clamp(1, MAX_PRESIGN_TTL_SECS);

        let scheme = self.endpoint_url.scheme();
        let ep_host = self
            .endpoint_url
            .host_str()
            .ok_or_else(|| ServerError::Config("missing S3 endpoint host".to_string()))?;
        let port = self.endpoint_url.port();
        let is_default_port = matches!(
            (scheme, port),
            ("http", Some(80)) | ("https", Some(443)) | (_, None)
        );
        let base_path = self.endpoint_url.path().trim_end_matches('/');

        let (host_only, canonical_uri) = if self.config.path_style {
            let encoded_bucket = aws_uri_encode(&self.config.bucket, true);
            let uri = format!(
                "{base_path}/{encoded_bucket}/{}",
                aws_uri_encode(clean_key, false)
            );
            (ep_host.to_string(), uri)
        } else {
            let vhost = format!("{}.{ep_host}", self.config.bucket);
            let uri = format!("{base_path}/{}", aws_uri_encode(clean_key, false));
            (vhost, uri)
        };

        let host_header = if is_default_port {
            host_only
        } else {
            format!("{host_only}:{}", port.expect("non-default port is Some"))
        };

        let amz_date = timestamp.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = timestamp.format("%Y%m%d").to_string();
        let credential_scope = format!("{date_stamp}/{}/s3/aws4_request", self.config.region);
        let credential = format!("{}/{credential_scope}", self.config.access_key_id);

        let mut query_params = vec![
            (
                "X-Amz-Algorithm".to_string(),
                "AWS4-HMAC-SHA256".to_string(),
            ),
            ("X-Amz-Credential".to_string(), credential),
            ("X-Amz-Date".to_string(), amz_date.clone()),
            ("X-Amz-Expires".to_string(), ttl.to_string()),
            ("X-Amz-SignedHeaders".to_string(), "host".to_string()),
        ];
        if let Some(ref tok) = self.config.session_token {
            query_params.push(("X-Amz-Security-Token".to_string(), tok.trim().to_string()));
        }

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

        let canonical_headers = format!("host:{host_header}\n");
        let signed_headers = "host";
        let canonical_request = format!(
            "{}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\nUNSIGNED-PAYLOAD",
            direction.http_method()
        );
        let canonical_request_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));

        let string_to_sign =
            format!("AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{canonical_request_hash}");

        let k_secret = format!("AWS4{}", self.config.secret_access_key);
        let k_date = hmac_sha256(k_secret.as_bytes(), date_stamp.as_bytes());
        let k_region = hmac_sha256(&k_date, self.config.region.as_bytes());
        let k_service = hmac_sha256(&k_region, b"s3");
        let k_signing = hmac_sha256(&k_service, b"aws4_request");
        let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

        Ok(format!(
            "{scheme}://{host_header}{canonical_uri}?{canonical_query}&X-Amz-Signature={signature}"
        ))
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn matches_official_aws_s3_sigv4_presigned_url_golden_vector() {
        // Official AWS Signature Version 4 Query Parameter Authentication test vector:
        // https://docs.aws.amazon.com/AmazonS3/latest/API/sigv4-query-string-auth.html
        let signer = PresignSigner::new(S3PresignConfig {
            bucket: "examplebucket".to_string(),
            region: "us-east-1".to_string(),
            endpoint: Some("https://s3.amazonaws.com".to_string()),
            prefix: String::new(),
            path_style: false,
            access_key_id: "AKIAIOSFODNN7EXAMPLE".to_string(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
            session_token: None,
            default_ttl_secs: 86400,
        })
        .unwrap();

        let ts = Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap();
        let url = signer
            .presign_at(PresignDirection::Get, "test.txt", 86400, ts)
            .unwrap();

        assert_eq!(
            url,
            "https://examplebucket.s3.amazonaws.com/test.txt?\
             X-Amz-Algorithm=AWS4-HMAC-SHA256&\
             X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request&\
             X-Amz-Date=20130524T000000Z&\
             X-Amz-Expires=86400&\
             X-Amz-SignedHeaders=host&\
             X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
        );
    }

    #[test]
    fn supports_minio_path_style_and_r2_endpoints() {
        let minio = PresignSigner::new(S3PresignConfig {
            bucket: "huma-corp".to_string(),
            region: "us-east-1".to_string(),
            endpoint: Some("http://127.0.0.1:9000".to_string()),
            prefix: "prod".to_string(),
            path_style: true,
            access_key_id: "minioadmin".to_string(),
            secret_access_key: "minioadmin".to_string(),
            session_token: Some("temp-sec-token".to_string()),
            default_ttl_secs: 900,
        })
        .unwrap();

        let org = OrgId::new("acme").unwrap();
        let hash = ContentHash::parse(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        )
        .unwrap();
        let key = minio.object_key_for(&org, ObjectKind::Pack, &hash);
        assert_eq!(
            key,
            "prod/orgs/acme/v2/objects/packs/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.hpack"
        );

        let url = minio.presign(PresignDirection::Put, &key, Some(900)).unwrap();
        assert!(url.starts_with("http://127.0.0.1:9000/huma-corp/prod/orgs/acme/v2/objects/packs/aa/"));
        assert!(url.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
        assert!(url.contains("X-Amz-Expires=900"));
        assert!(url.contains("X-Amz-Security-Token=temp-sec-token"));
        assert!(url.contains("X-Amz-Signature="));
    }
}
