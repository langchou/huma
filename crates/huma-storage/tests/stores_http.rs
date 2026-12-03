//! Local mock HTTP/1.1 server (`tokio::net::TcpListener`) tests for all concrete pure-Rust
//! `ObjectStore` backends:
//! - `S3ObjectStore` (AWS SigV4 Authorization validation, paginated ListObjectsV2, If-None-Match 412, 503 retry)
//! - `WebdavObjectStore` (Basic auth, recursive MKCOL, PROPFIND Depth: infinity & Depth: 1 BFS, PUT/GET/DELETE, If-Match & If-None-Match 412)
//! - `GoogleDriveObjectStore` (simple multipart + >5 MiB resumable 308 upload, single-flight 401 OAuth2 token refresh, 15 GiB / 30 TB / Unlimited `about` quota)
//! - `LocalObjectStore` + `create_object_store` factory + Mode A end-to-end local filesystem sync

use huma_core::cas::LocalCasStore;
use huma_core::db::V2Database;
use huma_core::dlp::DefaultDlpScanner;
use huma_core::fingerprint::ProjectIdentity;
use huma_core::hlc::HlcClock;
use huma_core::ids::{HarnessId, ProjectId};
use huma_core::ingest::{ingest_exported_session, IngestRequest, IngestTurn};
use huma_core::model::{ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType};
use huma_core::traits::DlpPolicy;
use huma_storage::{
    create_object_store, format_bytes_human, resolve_gdrive_quota_policy, GdriveSpace,
    GoogleDriveConfig, GoogleDriveObjectStore, HydrationMode, LocalObjectStore, ModeACatalog,
    ModeASyncEngine, ObjectStore, PushOptions, PutOptions, RemoteConfig, RemoteCredentials,
    RemoteKind, RemoteQuotaPreset, S3Config, S3Credentials, S3ObjectStore, StorageError,
    WebdavConfig, WebdavObjectStore, GOOGLE_DRIVE_FREE_STORAGE_GIB,
    GOOGLE_DRIVE_SAFE_CAP_BYTES,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

// ---------------------------------------------------------------------------
// Minimal Pure-Rust Mock HTTP/1.1 Server over tokio::net::TcpListener
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct MockRequest {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

#[derive(Debug, Clone)]
struct MockResponse {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl MockResponse {
    fn new(status: u16, reason: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            reason,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    fn header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }

    fn json(status: u16, value: &serde_json::Value) -> Self {
        Self::new(
            status,
            status_reason(status),
            serde_json::to_vec(value).unwrap(),
        )
        .header("Content-Type", "application/json")
    }
}

fn status_reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        207 => "Multi-Status",
        308 => "Resume Incomplete",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        412 => "Precondition Failed",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

type MockHandler = Arc<
    dyn Fn(MockRequest) -> Pin<Box<dyn Future<Output = MockResponse> + Send>> + Send + Sync,
>;

async fn spawn_mock_http_server(handler: MockHandler) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://127.0.0.1:{}", addr.port());

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let h = handler.clone();
            tokio::spawn(async move {
                while let Some(req) = read_http_request(&mut stream).await {
                    let keep_alive = req
                        .headers
                        .get("connection")
                        .map(|v| !v.eq_ignore_ascii_case("close"))
                        .unwrap_or(true);
                    let resp = h(req).await;
                    if write_http_response(&mut stream, &resp, keep_alive)
                        .await
                        .is_err()
                    {
                        break;
                    }
                    if !keep_alive {
                        break;
                    }
                }
            });
        }
    });

    (base_url, handle)
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<MockRequest> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    }

    let head_str = String::from_utf8_lossy(&buf[..header_end - 4]);
    let mut lines = head_str.split("\r\n");
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);

    let mut body = buf[header_end..].to_vec();
    while body.len() < content_len {
        let remaining = content_len - body.len();
        let mut chunk = vec![0u8; remaining.min(64 * 1024)];
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_len);

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => {
            let mut map = HashMap::new();
            for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
                map.insert(k.into_owned(), v.into_owned());
            }
            (p.to_string(), map)
        }
        None => (target.clone(), HashMap::new()),
    };

    Some(MockRequest {
        method,
        path,
        query,
        headers,
        body,
    })
}

async fn write_http_response(
    stream: &mut tokio::net::TcpStream,
    resp: &MockResponse,
    keep_alive: bool,
) -> std::io::Result<()> {
    let mut out = format!("HTTP/1.1 {} {}\r\n", resp.status, resp.reason);
    let mut has_len = false;
    for (k, v) in &resp.headers {
        if k.eq_ignore_ascii_case("content-length") {
            has_len = true;
        }
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    if !has_len {
        out.push_str(&format!("Content-Length: {}\r\n", resp.body.len()));
    }
    if keep_alive {
        out.push_str("Connection: keep-alive\r\n");
    } else {
        out.push_str("Connection: close\r\n");
    }
    out.push_str("\r\n");
    stream.write_all(out.as_bytes()).await?;
    if !resp.body.is_empty() {
        stream.write_all(&resp.body).await?;
    }
    stream.flush().await
}

// ---------------------------------------------------------------------------
// 1. S3ObjectStore Mock HTTP Test (SigV4, ListObjectsV2 Pagination, 412, 503 Retry)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn s3_object_store_sigv4_pagination_precondition_and_retry() {
    type MockS3Objects = Arc<Mutex<BTreeMap<String, (Vec<u8>, String)>>>;
    let objects: MockS3Objects = Arc::new(Mutex::new(BTreeMap::new()));
    let flaky_attempts = Arc::new(AtomicUsize::new(0));
    let validated_sigv4_count = Arc::new(AtomicUsize::new(0));

    let objs_h = objects.clone();
    let flaky_h = flaky_attempts.clone();
    let sig_h = validated_sigv4_count.clone();

    let handler: MockHandler = Arc::new(move |req: MockRequest| {
        let objs = objs_h.clone();
        let flaky = flaky_h.clone();
        let sigs = sig_h.clone();
        Box::pin(async move {
            // Strictly validate AWS Signature Version 4 headers on EVERY request!
            let auth = req.headers.get("authorization").cloned().unwrap_or_default();
            let amz_date = req.headers.get("x-amz-date").cloned().unwrap_or_default();
            let content_sha = req
                .headers
                .get("x-amz-content-sha256")
                .cloned()
                .unwrap_or_default();
            let valid_sig = auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIA_TEST_KEY/")
                && auth.contains("/auto/s3/aws4_request, SignedHeaders=")
                && auth.contains("Signature=")
                && amz_date.len() == 16
                && content_sha.len() == 64;
            if !valid_sig {
                return MockResponse::new(403, "Forbidden", b"invalid SigV4 headers");
            }
            sigs.fetch_add(1, Ordering::Relaxed);

            // Bucket-level ListObjectsV2: GET /test-bucket?list-type=2...
            if req.method == "GET" && req.path == "/test-bucket" {
                let prefix = req.query.get("prefix").cloned().unwrap_or_default();
                let cont = req.query.get("continuation-token").cloned();
                let guard = objs.lock().unwrap();
                let matching: Vec<(String, usize, String)> = guard
                    .iter()
                    .filter(|(k, _)| k.starts_with(&prefix))
                    .map(|(k, (b, etag))| (k.clone(), b.len(), etag.clone()))
                    .collect();

                // Force 2-page pagination when > 2 keys match!
                let page_size = 2usize;
                let start_idx = match cont.as_deref() {
                    Some("page-2") => page_size,
                    _ => 0,
                };
                let slice_end = (start_idx + page_size).min(matching.len());
                let is_truncated = slice_end < matching.len();
                let mut xml = String::from(
                    r#"<?xml version="1.0" encoding="UTF-8"?><ListBucketResult>"#,
                );
                xml.push_str(&format!(
                    "<IsTruncated>{}</IsTruncated>",
                    if is_truncated { "true" } else { "false" }
                ));
                if is_truncated {
                    xml.push_str("<NextContinuationToken>page-2</NextContinuationToken>");
                }
                for (k, sz, etag) in &matching[start_idx..slice_end] {
                    xml.push_str(&format!(
                        "<Contents><Key>{k}</Key><Size>{sz}</Size><ETag>{etag}</ETag><LastModified>2026-12-03T10:00:00Z</LastModified></Contents>"
                    ));
                }
                xml.push_str("</ListBucketResult>");
                return MockResponse::new(200, "OK", xml)
                    .header("Content-Type", "application/xml");
            }

            let Some(key) = req.path.strip_prefix("/test-bucket/") else {
                return MockResponse::new(404, "Not Found", b"no such bucket");
            };

            // Simulate transient 503 on first 2 attempts for "vault/flaky.bin"
            if key == "vault/flaky.bin" && req.method == "PUT" {
                let attempt = flaky.fetch_add(1, Ordering::Relaxed);
                if attempt < 2 {
                    return MockResponse::new(503, "Service Unavailable", b"SlowDown");
                }
            }

            match req.method.as_str() {
                "PUT" => {
                    let mut guard = objs.lock().unwrap();
                    if req.headers.get("if-none-match").map(String::as_str) == Some("*")
                        && guard.contains_key(key)
                    {
                        return MockResponse::new(412, "Precondition Failed", b"exists");
                    }
                    let etag = format!("\"etag-{}\"", req.body.len());
                    guard.insert(key.to_string(), (req.body, etag.clone()));
                    MockResponse::new(200, "OK", b"").header("ETag", etag)
                }
                "GET" => {
                    let guard = objs.lock().unwrap();
                    match guard.get(key) {
                        Some((bytes, etag)) => MockResponse::new(200, "OK", bytes.clone())
                            .header("ETag", etag.clone())
                            .header("Last-Modified", "Thu, 03 Dec 2026 10:00:00 GMT"),
                        None => MockResponse::new(404, "Not Found", b"NoSuchKey"),
                    }
                }
                "HEAD" => {
                    let guard = objs.lock().unwrap();
                    if guard.contains_key(key) {
                        MockResponse::new(200, "OK", b"")
                    } else {
                        MockResponse::new(404, "Not Found", b"")
                    }
                }
                "DELETE" => {
                    objs.lock().unwrap().remove(key);
                    MockResponse::new(204, "No Content", b"")
                }
                _ => MockResponse::new(405, "Method Not Allowed", b""),
            }
        })
    });

    let (base_url, server_handle) = spawn_mock_http_server(handler).await;

    let mut cfg = S3Config::new(
        RemoteKind::CfR2,
        "test-bucket",
        "auto",
        "AKIA_TEST_KEY",
        "SUPER_SECRET_TEST_KEY",
    );
    cfg.prefix = "vault".to_string();
    cfg.endpoint = Some(base_url.clone());
    cfg.path_style = true;
    cfg.retry_base_delay_ms = 5;
    cfg.max_retries = 4;

    let s3 = S3ObjectStore::new(cfg).unwrap();
    let ver = s3.verify().await.unwrap();
    assert!(ver.ok);
    assert_eq!(ver.kind, RemoteKind::CfR2);

    // Put 3 objects to trigger 2-page paginated ListObjectsV2!
    s3.put("v2/a.bin", b"alpha".to_vec(), PutOptions::default())
        .await
        .unwrap();
    s3.put("v2/b.bin", b"beta".to_vec(), PutOptions::default())
        .await
        .unwrap();
    s3.put("v2/c.bin", b"gamma".to_vec(), PutOptions::default())
        .await
        .unwrap();

    // Conditional If-None-Match: * fails with PreconditionFailed on existing key
    let err412 = s3
        .put(
            "v2/a.bin",
            b"overwrite".to_vec(),
            PutOptions {
                if_none_match: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err412, StorageError::PreconditionFailed { .. }));

    // Transient 503 retry succeeds automatically on 3rd attempt
    s3.put("flaky.bin", b"recovered!".to_vec(), PutOptions::default())
        .await
        .unwrap();
    assert_eq!(flaky_attempts.load(Ordering::Relaxed), 3);

    // Paginated ListObjectsV2 returns all 3 keys under `v2/`
    let listed = s3.list_prefix("v2/").await.unwrap();
    let keys: Vec<String> = listed.into_iter().map(|m| m.key).collect();
    assert_eq!(keys, vec!["v2/a.bin", "v2/b.bin", "v2/c.bin"]);

    // GET, exists, DELETE
    assert!(s3.exists("v2/b.bin").await.unwrap());
    let got = s3.get("v2/b.bin").await.unwrap().unwrap();
    assert_eq!(got.bytes, b"beta");
    s3.delete("v2/b.bin").await.unwrap();
    assert!(!s3.exists("v2/b.bin").await.unwrap());
    assert!(s3.get("v2/b.bin").await.unwrap().is_none());

    // Factory test for s3:// and oss://
    let factory_store = create_object_store(
        &RemoteConfig::new("my-r2", format!("r2://test-bucket/vault?endpoint={base_url}")),
        &RemoteCredentials::S3(S3Credentials {
            access_key_id: "AKIA_TEST_KEY".to_string(),
            secret_access_key: "SUPER_SECRET_TEST_KEY".to_string(),
            session_token: None,
            endpoint: None,
            region: Some("auto".to_string()),
            account_id: None,
        }),
    )
    .unwrap();
    assert_eq!(factory_store.kind(), RemoteKind::CfR2);
    assert!(factory_store.verify().await.unwrap().ok);

    assert!(validated_sigv4_count.load(Ordering::Relaxed) >= 10);
    server_handle.abort();
}

// ---------------------------------------------------------------------------
// 2. WebdavObjectStore Mock HTTP Test (MKCOL, PROPFIND Depth 1/inf, If-Match)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn webdav_object_store_mkcol_propfind_and_conditional_puts() {
    #[derive(Default)]
    struct DavState {
        dirs: HashSet<String>,
        files: BTreeMap<String, (Vec<u8>, String)>,
        forbid_depth_infinity: bool,
        mkcol_calls: usize,
    }

    let state = Arc::new(Mutex::new(DavState {
        dirs: HashSet::from(["/dav".to_string()]),
        files: BTreeMap::new(),
        forbid_depth_infinity: false,
        mkcol_calls: 0,
    }));

    let state_h = state.clone();
    let handler: MockHandler = Arc::new(move |req: MockRequest| {
        let st = state_h.clone();
        Box::pin(async move {
            // Require Basic auth (`alice:secret`)
            let auth = req.headers.get("authorization").cloned().unwrap_or_default();
            if auth != "Basic YWxpY2U6c2VjcmV0" {
                return MockResponse::new(401, "Unauthorized", b"auth required");
            }

            let path = req.path.trim_end_matches('/').to_string();
            let mut guard = st.lock().unwrap();

            match req.method.as_str() {
                "MKCOL" => {
                    guard.mkcol_calls += 1;
                    if guard.dirs.contains(&path) {
                        return MockResponse::new(405, "Method Not Allowed", b"already exists");
                    }
                    guard.dirs.insert(path);
                    MockResponse::new(201, "Created", b"")
                }
                "PUT" => {
                    let parent = path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
                    if !guard.dirs.contains(parent) {
                        return MockResponse::new(409, "Conflict", b"missing parent collection");
                    }
                    if req.headers.get("if-none-match").map(String::as_str) == Some("*")
                        && guard.files.contains_key(&path)
                    {
                        return MockResponse::new(412, "Precondition Failed", b"exists");
                    }
                    if let Some(expected) = req.headers.get("if-match") {
                        let cur = guard.files.get(&path).map(|(_, e)| e.as_str());
                        if cur != Some(expected.as_str()) {
                            return MockResponse::new(412, "Precondition Failed", b"etag mismatch");
                        }
                    }
                    let next_ver = guard.files.len() + req.body.len();
                    let etag = format!("\"dav-{next_ver}\"");
                    guard.files.insert(path, (req.body, etag.clone()));
                    MockResponse::new(201, "Created", b"").header("ETag", etag)
                }
                "GET" => match guard.files.get(&path) {
                    Some((bytes, etag)) => MockResponse::new(200, "OK", bytes.clone())
                        .header("ETag", etag.clone()),
                    None => MockResponse::new(404, "Not Found", b""),
                },
                "HEAD" => {
                    if guard.files.contains_key(&path) {
                        MockResponse::new(200, "OK", b"")
                    } else {
                        MockResponse::new(404, "Not Found", b"")
                    }
                }
                "DELETE" => {
                    guard.files.remove(&path);
                    MockResponse::new(204, "No Content", b"")
                }
                "PROPFIND" => {
                    let depth = req
                        .headers
                        .get("depth")
                        .cloned()
                        .unwrap_or_else(|| "1".to_string());
                    if depth == "infinity" && guard.forbid_depth_infinity {
                        return MockResponse::new(403, "Forbidden", b"Depth infinity disallowed");
                    }
                    if !guard.dirs.contains(&path) {
                        return MockResponse::new(404, "Not Found", b"");
                    }

                    let mut xml = String::from(
                        r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:">"#,
                    );
                    // Self collection
                    xml.push_str(&format!(
                        "<D:response><D:href>{path}/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>"
                    ));

                    let prefix = format!("{path}/");
                    if depth != "0" {
                        for d in &guard.dirs {
                            if let Some(rest) = d.strip_prefix(&prefix) {
                                if depth == "infinity" || !rest.contains('/') {
                                    xml.push_str(&format!(
                                        "<D:response><D:href>{d}/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>"
                                    ));
                                }
                            }
                        }
                        for (f, (bytes, etag)) in &guard.files {
                            if let Some(rest) = f.strip_prefix(&prefix) {
                                if depth == "infinity" || !rest.contains('/') {
                                    xml.push_str(&format!(
                                        "<D:response><D:href>{f}</D:href><D:propstat><D:prop><D:resourcetype/><D:getcontentlength>{}</D:getcontentlength><D:getetag>{etag}</D:getetag></D:prop></D:propstat></D:response>",
                                        bytes.len()
                                    ));
                                }
                            }
                        }
                    }

                    xml.push_str("</D:multistatus>");
                    MockResponse::new(207, "Multi-Status", xml)
                        .header("Content-Type", "application/xml")
                }
                _ => MockResponse::new(405, "Method Not Allowed", b""),
            }
        })
    });

    let (base_url, server_handle) = spawn_mock_http_server(handler).await;
    let mut cfg = WebdavConfig::new(format!("{base_url}/dav"));
    cfg.username = Some("alice".to_string());
    cfg.password = Some("secret".to_string());
    cfg.retry_base_delay_ms = 5;

    let dav = WebdavObjectStore::new(cfg).unwrap();
    assert!(dav.verify().await.unwrap().ok);

    // PUT to nested path triggers automatic recursive MKCOL after 409!
    let r1 = dav
        .put("v2/writers/pc1/cursor.json", b"{\"v\":1}".to_vec(), PutOptions::default())
        .await
        .unwrap();
    assert!(state.lock().unwrap().mkcol_calls >= 3);
    let etag1 = r1.etag.unwrap();

    // If-None-Match: * fails with PreconditionFailed
    let err_inm = dav
        .put(
            "v2/writers/pc1/cursor.json",
            b"{\"v\":2}".to_vec(),
            PutOptions {
                if_none_match: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err_inm, StorageError::PreconditionFailed { .. }));

    // If-Match with stale ETag fails; matching ETag succeeds!
    let err_im = dav
        .put(
            "v2/writers/pc1/cursor.json",
            b"{\"v\":2}".to_vec(),
            PutOptions {
                if_match: Some("\"stale\"".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err_im, StorageError::PreconditionFailed { .. }));

    dav.put(
        "v2/writers/pc1/cursor.json",
        b"{\"v\":2}".to_vec(),
        PutOptions {
            if_match: Some(etag1),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        dav.get("v2/writers/pc1/cursor.json").await.unwrap().unwrap().bytes,
        b"{\"v\":2}"
    );

    dav.put("v2/vault.json", b"{}".to_vec(), PutOptions::default())
        .await
        .unwrap();

    // PROPFIND with Depth: infinity
    let list_inf: Vec<String> = dav
        .list_prefix("v2/")
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.key)
        .collect();
    assert_eq!(list_inf, vec!["v2/vault.json", "v2/writers/pc1/cursor.json"]);

    // PROPFIND with Depth: infinity forbidden (403) -> automatic Depth: 1 BFS fallback!
    state.lock().unwrap().forbid_depth_infinity = true;
    let list_bfs: Vec<String> = dav
        .list_prefix("v2/")
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.key)
        .collect();
    assert_eq!(list_bfs, vec!["v2/vault.json", "v2/writers/pc1/cursor.json"]);

    dav.delete("v2/vault.json").await.unwrap();
    assert!(!dav.exists("v2/vault.json").await.unwrap());

    server_handle.abort();
}

// ---------------------------------------------------------------------------
// 3. GoogleDriveObjectStore Mock HTTP Test (401 Refresh, >5MiB 308 Resumable, Quotas)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn gdrive_object_store_refresh_resumable_308_and_real_quotas() {
    #[derive(Clone)]
    struct DriveFile {
        id: String,
        name: String,
        parent: String,
        mime_type: String,
        bytes: Vec<u8>,
        version: u64,
    }

    struct DriveState {
        valid_token: String,
        refresh_count: usize,
        next_id: usize,
        files: HashMap<String, DriveFile>,
        resumable_sessions: HashMap<String, (String, String, usize, Vec<u8>)>, // session_id -> (parent, name, total, buf)
        quota_mode: String, // "15gib" | "30tb" | "unlimited"
        resumable_308_count: usize,
    }

    let state = Arc::new(Mutex::new(DriveState {
        valid_token: "fresh-access-token".to_string(),
        refresh_count: 0,
        next_id: 1,
        files: HashMap::new(),
        resumable_sessions: HashMap::new(),
        quota_mode: "15gib".to_string(),
        resumable_308_count: 0,
    }));

    let state_h = state.clone();
    let handler: MockHandler = Arc::new(move |req: MockRequest| {
        let st = state_h.clone();
        Box::pin(async move {
            // OAuth2 token endpoint (no bearer required)
            if req.method == "POST" && req.path == "/token" {
                let mut guard = st.lock().unwrap();
                guard.refresh_count += 1;
                return MockResponse::json(
                    200,
                    &serde_json::json!({
                        "access_token": guard.valid_token,
                        "expires_in": 3600,
                        "token_type": "Bearer"
                    }),
                );
            }

            // Validate Bearer token -> return 401 if expired/stale!
            let expected_auth = format!("Bearer {}", st.lock().unwrap().valid_token);
            if req.headers.get("authorization").map(String::as_str) != Some(expected_auth.as_str()) {
                return MockResponse::json(
                    401,
                    &serde_json::json!({"error": {"code": 401, "message": "Invalid Credentials"}}),
                );
            }

            // GET /drive/v3/about
            if req.method == "GET" && req.path == "/drive/v3/about" {
                let mode = st.lock().unwrap().quota_mode.clone();
                let sq = match mode.as_str() {
                    "15gib" => serde_json::json!({
                        "limit": GOOGLE_DRIVE_FREE_STORAGE_GIB.to_string(),
                        "usage": "2147483648",
                        "usageInDrive": "1073741824",
                        "usageInDriveTrash": "1024"
                    }),
                    "30tb" => serde_json::json!({
                        "limit": "32985348833280",
                        "usage": "1099511627776",
                        "usageInDrive": "1099511627776",
                        "usageInDriveTrash": "0"
                    }),
                    _ => serde_json::json!({
                        "usage": "500000000000",
                        "usageInDrive": "500000000000"
                    }),
                };
                return MockResponse::json(
                    200,
                    &serde_json::json!({
                        "user": {"emailAddress": "alice@example.com"},
                        "storageQuota": sq
                    }),
                );
            }

            // GET /drive/v3/files (search / list with pagination!)
            if req.method == "GET" && req.path == "/drive/v3/files" {
                let q = req.query.get("q").cloned().unwrap_or_default();
                let page_tok = req.query.get("pageToken").cloned();
                let guard = st.lock().unwrap();

                let mut matched: Vec<&DriveFile> = guard
                    .files
                    .values()
                    .filter(|f| {
                        let parent_ok = !q.contains("in parents")
                            || q.contains(&format!("'{}' in parents", f.parent));
                        let name_ok = !q.contains("name = '")
                            || q.contains(&format!("name = '{}'", f.name));
                        let folder_only =
                            q.contains("mimeType = 'application/vnd.google-apps.folder'");
                        let file_only =
                            q.contains("mimeType != 'application/vnd.google-apps.folder'");
                        let mime_ok = if folder_only {
                            f.mime_type == "application/vnd.google-apps.folder"
                        } else if file_only {
                            f.mime_type != "application/vnd.google-apps.folder"
                        } else {
                            true
                        };
                        parent_ok && name_ok && mime_ok
                    })
                    .collect();
                matched.sort_by(|a, b| a.name.cmp(&b.name));

                // Paginate when > 1 result to test nextPageToken handling!
                let start = if page_tok.as_deref() == Some("pt2") { 1 } else { 0 };
                let end = (start + 1).min(matched.len());
                let has_next = end < matched.len() && req.query.get("fields").is_some_and(|f| f.contains("nextPageToken"));
                let files_json: Vec<serde_json::Value> = matched[start..end]
                    .iter()
                    .map(|f| {
                        serde_json::json!({
                            "id": f.id,
                            "name": f.name,
                            "version": f.version.to_string(),
                            "size": f.bytes.len().to_string(),
                            "mimeType": f.mime_type,
                            "modifiedTime": "2026-12-03T10:00:00Z"
                        })
                    })
                    .collect();
                let mut resp = serde_json::json!({ "files": files_json });
                if has_next {
                    resp["nextPageToken"] = serde_json::json!("pt2");
                }
                return MockResponse::json(200, &resp);
            }

            // POST /drive/v3/files (create folder)
            if req.method == "POST" && req.path == "/drive/v3/files" {
                let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                let mut guard = st.lock().unwrap();
                let id = format!("id-{}", guard.next_id);
                guard.next_id += 1;
                let name = body["name"].as_str().unwrap().to_string();
                let parent = body["parents"][0].as_str().unwrap().to_string();
                let mime_type = body["mimeType"].as_str().unwrap().to_string();
                guard.files.insert(
                    id.clone(),
                    DriveFile {
                        id: id.clone(),
                        name: name.clone(),
                        parent,
                        mime_type,
                        bytes: Vec::new(),
                        version: 1,
                    },
                );
                return MockResponse::json(200, &serde_json::json!({ "id": id, "name": name }));
            }

            // POST /upload/drive/v3/files?uploadType=multipart OR resumable
            if req.method == "POST" && req.path == "/upload/drive/v3/files" {
                let upload_type = req.query.get("uploadType").cloned().unwrap_or_default();
                if upload_type == "multipart" {
                    // Extract boundary from Content-Type
                    let ct = req.headers.get("content-type").cloned().unwrap_or_default();
                    let boundary = ct.split("boundary=").nth(1).unwrap();
                    let delim = format!("--{boundary}");
                    let raw = &req.body;
                    let delim_bytes = delim.as_bytes();
                    let p1 = raw.windows(delim_bytes.len()).position(|w| w == delim_bytes).unwrap();
                    let after_p1 = &raw[p1 + delim_bytes.len()..];
                    let p2 = after_p1.windows(delim_bytes.len()).position(|w| w == delim_bytes).unwrap();
                    let part1 = &after_p1[..p2];
                    let part1_body_idx = part1.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                    let meta_json = &part1[part1_body_idx..part1.len().saturating_sub(2)];
                    let meta: serde_json::Value = serde_json::from_slice(meta_json).unwrap();

                    let after_p2 = &after_p1[p2 + delim_bytes.len()..];
                    let end_marker = format!("\r\n--{boundary}--");
                    let p2_end = after_p2
                        .windows(end_marker.len())
                        .position(|w| w == end_marker.as_bytes())
                        .unwrap();
                    let part2 = &after_p2[..p2_end];
                    let p2_body_idx = part2.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                    let file_bytes = part2[p2_body_idx..].to_vec();

                    let mut guard = st.lock().unwrap();
                    let id = format!("id-{}", guard.next_id);
                    guard.next_id += 1;
                    let name = meta["name"].as_str().unwrap().to_string();
                    let parent = meta["parents"][0].as_str().unwrap().to_string();
                    let len = file_bytes.len();
                    guard.files.insert(
                        id.clone(),
                        DriveFile {
                            id: id.clone(),
                            name: name.clone(),
                            parent,
                            mime_type: "application/octet-stream".to_string(),
                            bytes: file_bytes,
                            version: 1,
                        },
                    );
                    return MockResponse::json(
                        200,
                        &serde_json::json!({
                            "id": id,
                            "name": name,
                            "version": "1",
                            "size": len.to_string()
                        }),
                    );
                }

                if upload_type == "resumable" {
                    let meta: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                    let total = req
                        .headers
                        .get("x-upload-content-length")
                        .and_then(|s| s.parse::<usize>().ok())
                        .unwrap_or(0);
                    let mut guard = st.lock().unwrap();
                    let sess_id = format!("sess-{}", guard.next_id);
                    guard.next_id += 1;
                    let name = meta["name"].as_str().unwrap().to_string();
                    let parent = meta["parents"][0].as_str().unwrap().to_string();
                    guard.resumable_sessions.insert(
                        sess_id.clone(),
                        (parent, name, total, Vec::with_capacity(total)),
                    );
                    return MockResponse::new(200, "OK", b"")
                        .header("Location", format!("/upload/drive/v3/resumable/{sess_id}"));
                }
            }

            // PUT /upload/drive/v3/resumable/{sess_id} (chunked upload returning 308 -> 200!)
            if req.method == "PUT" && req.path.starts_with("/upload/drive/v3/resumable/") {
                let sess_id = req.path.trim_start_matches("/upload/drive/v3/resumable/");
                let mut guard = st.lock().unwrap();
                let (parent, name, total, mut acc) = match guard.resumable_sessions.remove(sess_id) {
                    Some(v) => v,
                    None => return MockResponse::new(404, "Not Found", b"no session"),
                };
                acc.extend_from_slice(&req.body);
                if acc.len() < total {
                    let end_byte = acc.len() - 1;
                    guard.resumable_308_count += 1;
                    guard
                        .resumable_sessions
                        .insert(sess_id.to_string(), (parent, name, total, acc));
                    return MockResponse::new(308, "Resume Incomplete", b"")
                        .header("Range", format!("bytes=0-{end_byte}"));
                }

                let id = format!("id-{}", guard.next_id);
                guard.next_id += 1;
                let len = acc.len();
                guard.files.insert(
                    id.clone(),
                    DriveFile {
                        id: id.clone(),
                        name: name.clone(),
                        parent,
                        mime_type: "application/octet-stream".to_string(),
                        bytes: acc,
                        version: 1,
                    },
                );
                return MockResponse::json(
                    200,
                    &serde_json::json!({
                        "id": id,
                        "name": name,
                        "version": "1",
                        "size": len.to_string()
                    }),
                );
            }

            // GET /drive/v3/files/{id}?alt=media
            if req.method == "GET" && req.path.starts_with("/drive/v3/files/") {
                let id = req.path.trim_start_matches("/drive/v3/files/");
                let guard = st.lock().unwrap();
                if let Some(f) = guard.files.get(id) {
                    if req.query.get("alt").map(String::as_str) == Some("media") {
                        return MockResponse::new(200, "OK", f.bytes.clone());
                    }
                    return MockResponse::json(
                        200,
                        &serde_json::json!({"id": f.id, "name": f.name, "mimeType": f.mime_type}),
                    );
                }
                return MockResponse::new(404, "Not Found", b"not found");
            }

            MockResponse::new(404, "Not Found", b"unhandled")
        })
    });

    let (base_url, server_handle) = spawn_mock_http_server(handler).await;

    // Configure GoogleDriveObjectStore with an EXPIRED token to exercise single-flight 401 refresh!
    let cfg = GoogleDriveConfig {
        space: GdriveSpace::Drive,
        folder_path: "HumaVault".to_string(),
        client_id: Some("test-client-id".to_string()),
        client_secret: Some("test-client-secret".to_string()),
        refresh_token: Some("test-refresh-token".to_string()),
        access_token: Some("stale-expired-token".to_string()),
        api_base_url: format!("{base_url}/drive/v3"),
        upload_base_url: format!("{base_url}/upload/drive/v3"),
        token_url: format!("{base_url}/token"),
        // Use standard 5 MiB threshold & 2 MiB chunk size so a 6 MiB upload produces multiple 308 rounds!
        resumable_threshold_bytes: 5 * 1024 * 1024,
        resumable_chunk_bytes: 2 * 1024 * 1024,
        retry_base_delay_ms: 5,
        ..Default::default()
    };

    let gdrive = Arc::new(GoogleDriveObjectStore::new(cfg).unwrap());

    // Fire 5 concurrent verify() calls with the stale token -> MUST trigger ONLY ONE OAuth2 refresh!
    let mut ver_tasks = Vec::new();
    for _ in 0..5 {
        let g = gdrive.clone();
        ver_tasks.push(tokio::spawn(async move { g.verify().await.unwrap() }));
    }
    for t in ver_tasks {
        assert!(t.await.unwrap().ok);
    }
    assert_eq!(
        state.lock().unwrap().refresh_count,
        1,
        "single-flight mutex MUST coalesce concurrent 401 refreshes into 1 token call"
    );

    // 1. Simple multipart upload (<= 5 MiB)
    gdrive
        .put("v2/vault.json", b"{\"protocolVersion\":2}".to_vec(), PutOptions::default())
        .await
        .unwrap();
    let got_small = gdrive.get("v2/vault.json").await.unwrap().unwrap();
    assert_eq!(got_small.bytes, b"{\"protocolVersion\":2}");

    // 2. Resumable chunked upload (> 5 MiB -> 6 MiB across 3 chunks with HTTP 308 Resume Incomplete!)
    let big_payload: Vec<u8> = (0..(6 * 1024 * 1024)).map(|i| (i % 251) as u8).collect();
    gdrive
        .put("v2/big.hchk", big_payload.clone(), PutOptions::default())
        .await
        .unwrap();
    assert_eq!(
        state.lock().unwrap().resumable_308_count,
        2,
        "6 MiB in 2 MiB chunks must receive 2 HTTP 308 Resume Incomplete responses"
    );
    let got_big = gdrive.get("v2/big.hchk").await.unwrap().unwrap();
    assert_eq!(got_big.bytes, big_payload);

    // 3. Paginated list_prefix (`nextPageToken`) returns both files under `v2/`
    let listed: Vec<String> = gdrive
        .list_prefix("v2/")
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.key)
        .collect();
    assert_eq!(listed, vec!["v2/big.hchk", "v2/vault.json"]);

    // 4. Live `storage_quota()` across 15 GiB Free / 30 TB Paid / Unlimited Workspace!
    let q15 = gdrive.storage_quota().await.unwrap().unwrap();
    assert!(!q15.unlimited);
    assert_eq!(q15.total_bytes, Some(GOOGLE_DRIVE_FREE_STORAGE_GIB));
    let pol15 = resolve_gdrive_quota_policy(None, None, Some(&q15));
    assert_eq!(pol15.preset, RemoteQuotaPreset::GdriveFree);
    assert_eq!(pol15.max_bytes, Some(GOOGLE_DRIVE_SAFE_CAP_BYTES));

    state.lock().unwrap().quota_mode = "30tb".to_string();
    let q30 = gdrive.storage_quota().await.unwrap().unwrap();
    assert!(!q30.unlimited);
    assert_eq!(q30.total_bytes, Some(32_985_348_833_280));
    assert_eq!(format_bytes_human(q30.total_bytes.unwrap()), "32.99 TB");
    let pol30 = resolve_gdrive_quota_policy(None, None, Some(&q30));
    assert_eq!(pol30.preset, RemoteQuotaPreset::Custom);
    assert_eq!(pol30.max_bytes, Some(32_985_348_833_280));

    state.lock().unwrap().quota_mode = "unlimited".to_string();
    let qunlim = gdrive.storage_quota().await.unwrap().unwrap();
    assert!(qunlim.unlimited);
    assert_eq!(qunlim.total_bytes, None);
    let pol_unlim = resolve_gdrive_quota_policy(None, None, Some(&qunlim));
    assert_eq!(pol_unlim.preset, RemoteQuotaPreset::Unlimited);
    assert_eq!(pol_unlim.max_bytes, None);

    server_handle.abort();
}

// ---------------------------------------------------------------------------
// 4. LocalObjectStore + Factory + Full Mode A Local Filesystem Sync Test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn local_object_store_atomic_conditional_and_mode_a_sync_roundtrip() {
    let remote_dir = tempfile::tempdir().unwrap();
    let cfg = RemoteConfig::new(
        "local-backup",
        format!("local://{}", remote_dir.path().display()),
    );
    let store = create_object_store(&cfg, &RemoteCredentials::None).unwrap();
    assert_eq!(store.kind(), RemoteKind::Local);
    assert!(store.supports_conditional_put());
    assert!(store.verify().await.unwrap().ok);

    // Atomic create_new(true) If-None-Match test
    let r1 = store
        .put(
            "probe/lock.txt",
            b"first".to_vec(),
            PutOptions {
                if_none_match: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(r1.created);
    let etag1 = r1.etag.unwrap();

    let err_exists = store
        .put(
            "probe/lock.txt",
            b"second".to_vec(),
            PutOptions {
                if_none_match: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err_exists, StorageError::PreconditionFailed { .. }));

    // If-Match mismatch vs match
    let err_stale = store
        .put(
            "probe/lock.txt",
            b"second".to_vec(),
            PutOptions {
                if_match: Some("\"wrong\"".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err_stale, StorageError::PreconditionFailed { .. }));

    store
        .put(
            "probe/lock.txt",
            b"second".to_vec(),
            PutOptions {
                if_match: Some(etag1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.get("probe/lock.txt").await.unwrap().unwrap().bytes,
        b"second"
    );

    // Full Mode A bidirectional sync between PC 1 & PC 2 over LocalObjectStore
    let local_store: Arc<dyn ObjectStore> = Arc::new(LocalObjectStore::new(remote_dir.path()));
    let cat1 = Arc::new(ModeACatalog::new(local_store.clone()));
    let cat2 = Arc::new(ModeACatalog::new(local_store));
    let eng1 = ModeASyncEngine::new(cat1);
    let eng2 = ModeASyncEngine::new(cat2);

    let d1 = tempfile::tempdir().unwrap();
    let d2 = tempfile::tempdir().unwrap();
    let db1 = V2Database::open(d1.path().join("index.db")).unwrap();
    let cas1 = LocalCasStore::open(d1.path()).unwrap();
    let clk1 = HlcClock::for_device("mac-1");

    let db2 = V2Database::open(d2.path().join("index.db")).unwrap();
    let cas2 = LocalCasStore::open(d2.path()).unwrap();
    let clk2 = HlcClock::for_device("mac-2");

    let dlp = DefaultDlpScanner::new();
    let req = IngestRequest {
        device_id: "mac-1".to_string(),
        harness: HarnessId::Codex,
        conversation_id: Some("local-conv-1".to_string()),
        title: "Local Disk Sync".to_string(),
        project_identity_override: Some(ProjectIdentity {
            project_id: ProjectId::new("git-1234567890abcdef").unwrap(),
            name: "local-proj".to_string(),
            kind: ProjectKind::Git,
            root_path: None,
            git_root_commit: None,
            git_remote_url: None,
            raw_git_remote_url: None,
            code_commit_sha: None,
            code_branch: None,
        }),
        turns: vec![IngestTurn {
            step_index: Some(0),
            role: TurnRole::User,
            turn_type: TurnType::Message,
            content: "Syncing over LocalObjectStore atomically".to_string(),
            thinking: None,
            tool_calls: vec![],
            model: None,
            status: TurnStatus::Completed,
            usage: None,
            code_provenance: None,
            created_at: "2026-12-03T12:00:00Z".to_string(),
            metadata: None,
        }],
        snapshot_kind: SnapshotKind::HeadLatest,
        ..Default::default()
    };

    ingest_exported_session(&req, &db1, &cas1, &clk1, &dlp, &DlpPolicy::default()).unwrap();
    let bi1 = eng1
        .sync_bidirectional(
            &db1,
            &cas1,
            &clk1,
            "local-backup",
            HydrationMode::OnDemand,
            &PushOptions::new("mac-1"),
        )
        .await
        .unwrap();
    assert!(bi1.push.events_pushed >= 3);

    let bi2 = eng2
        .sync_bidirectional(
            &db2,
            &cas2,
            &clk2,
            "local-backup",
            HydrationMode::OnDemand,
            &PushOptions::new("mac-2"),
        )
        .await
        .unwrap();
    assert_eq!(bi2.pull.turns_indexed, 1);
    assert_eq!(db2.count_sessions(None).unwrap(), 1);
}

// ---------------------------------------------------------------------------
// 5. P1 Regression: WebDAV Encoded Base Path (Spaces + Chinese Characters)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn webdav_encoded_base_path_with_spaces_and_chinese_lists_and_syncs() {
    #[derive(Default)]
    struct EncodedDavState {
        dirs: HashSet<String>,
        files: BTreeMap<String, Vec<u8>>,
        forbid_depth_infinity: bool,
    }

    // Stored paths in the mock server match wire percent-encoded request paths
    let root_encoded = "/dav/My%20Vault/%E5%90%8C%E6%AD%A5";
    let state = Arc::new(Mutex::new(EncodedDavState {
        dirs: HashSet::from([root_encoded.to_string()]),
        files: BTreeMap::new(),
        forbid_depth_infinity: false,
    }));

    let state_h = state.clone();
    let handler: MockHandler = Arc::new(move |req: MockRequest| {
        let st = state_h.clone();
        Box::pin(async move {
            let path = req.path.trim_end_matches('/').to_string();
            let mut guard = st.lock().unwrap();

            match req.method.as_str() {
                "MKCOL" => {
                    let parent = path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
                    if !guard.dirs.contains(parent) {
                        return MockResponse::new(409, "Conflict", b"missing parent");
                    }
                    if guard.dirs.contains(&path) {
                        return MockResponse::new(405, "Method Not Allowed", b"exists");
                    }
                    guard.dirs.insert(path);
                    MockResponse::new(201, "Created", b"")
                }
                "PUT" => {
                    let parent = path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
                    if !guard.dirs.contains(parent) {
                        return MockResponse::new(409, "Conflict", b"missing parent");
                    }
                    guard.files.insert(path, req.body);
                    MockResponse::new(201, "Created", b"")
                }
                "GET" => match guard.files.get(&path) {
                    Some(b) => MockResponse::new(200, "OK", b.clone()),
                    None => MockResponse::new(404, "Not Found", b""),
                },
                "DELETE" => {
                    guard.files.remove(&path);
                    MockResponse::new(204, "No Content", b"")
                }
                "PROPFIND" => {
                    let depth = req
                        .headers
                        .get("depth")
                        .cloned()
                        .unwrap_or_else(|| "1".to_string());
                    if depth == "infinity" && guard.forbid_depth_infinity {
                        return MockResponse::new(403, "Forbidden", b"infinity disabled");
                    }
                    if !guard.dirs.contains(&path) {
                        return MockResponse::new(404, "Not Found", b"");
                    }

                    let mut xml = String::from(
                        r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:">"#,
                    );
                    xml.push_str(&format!(
                        "<D:response><D:href>{path}/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>"
                    ));
                    let prefix = format!("{path}/");
                    if depth != "0" {
                        for d in &guard.dirs {
                            if let Some(rest) = d.strip_prefix(&prefix) {
                                if depth == "infinity" || !rest.contains('/') {
                                    xml.push_str(&format!(
                                        "<D:response><D:href>{d}/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>"
                                    ));
                                }
                            }
                        }
                        for (f, bytes) in &guard.files {
                            if let Some(rest) = f.strip_prefix(&prefix) {
                                if depth == "infinity" || !rest.contains('/') {
                                    xml.push_str(&format!(
                                        "<D:response><D:href>{f}</D:href><D:propstat><D:prop><D:resourcetype/><D:getcontentlength>{}</D:getcontentlength></D:prop></D:propstat></D:response>",
                                        bytes.len()
                                    ));
                                }
                            }
                        }
                    }
                    xml.push_str("</D:multistatus>");
                    MockResponse::new(207, "Multi-Status", xml)
                        .header("Content-Type", "application/xml")
                }
                _ => MockResponse::new(405, "Method Not Allowed", b""),
            }
        })
    });

    let (base_url, server_handle) = spawn_mock_http_server(handler).await;

    // 1. Percent-encoded base URL with both spaces (%20) and Chinese UTF-8 (%E5%90%8C%E6%AD%A5)
    let mut cfg_encoded = WebdavConfig::new(format!("{base_url}{root_encoded}"));
    cfg_encoded.retry_base_delay_ms = 5;
    let dav_encoded = WebdavObjectStore::new(cfg_encoded).unwrap();
    assert!(dav_encoded.verify().await.unwrap().ok);

    dav_encoded
        .put("v2/vault.json", b"{\"v\":2}".to_vec(), PutOptions::default())
        .await
        .unwrap();
    dav_encoded
        .put(
            "v2/writers/pc1/cursor.json",
            b"{\"latest\":\"w1\"}".to_vec(),
            PutOptions::default(),
        )
        .await
        .unwrap();

    // Depth: infinity listing must match decoded base_path and return both keys!
    let listed_inf: Vec<String> = dav_encoded
        .list_prefix("v2/")
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.key)
        .collect();
    assert_eq!(listed_inf, vec!["v2/vault.json", "v2/writers/pc1/cursor.json"]);

    // Depth: 1 BFS fallback must ALSO match decoded base_path cleanly!
    state.lock().unwrap().forbid_depth_infinity = true;
    let listed_bfs: Vec<String> = dav_encoded
        .list_prefix("v2/")
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.key)
        .collect();
    assert_eq!(listed_bfs, vec!["v2/vault.json", "v2/writers/pc1/cursor.json"]);

    // 2. Unencoded base URL with literal spaces and Chinese characters works identically!
    let mut cfg_raw = WebdavConfig::new(format!("{base_url}/dav/My Vault/同步"));
    cfg_raw.retry_base_delay_ms = 5;
    let dav_raw = WebdavObjectStore::new(cfg_raw).unwrap();
    let listed_raw: Vec<String> = dav_raw
        .list_prefix("v2/")
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.key)
        .collect();
    assert_eq!(listed_raw, vec!["v2/vault.json", "v2/writers/pc1/cursor.json"]);
    assert_eq!(
        dav_raw.get("v2/vault.json").await.unwrap().unwrap().bytes,
        b"{\"v\":2}"
    );

    server_handle.abort();
}

// ---------------------------------------------------------------------------
// 6. P2-1 Regression: WebDAV ensure_parent_dirs Never MKCOLs Mount Root,
//    Handles 403 on Existing Ancestor, and Surfaces 409 Conflict Errors
// ---------------------------------------------------------------------------

#[tokio::test]
async fn webdav_ensure_parent_dirs_skips_mount_root_handles_403_and_surfaces_409() {
    struct MkcolTestState {
        dirs: HashSet<String>,
        files: BTreeMap<String, Vec<u8>>,
        mkcol_paths: Vec<String>,
        return_403_on_existing: bool,
        force_409_on_path: Option<String>,
        force_403_nonexistent_path: Option<String>,
    }

    let state = Arc::new(Mutex::new(MkcolTestState {
        dirs: HashSet::from(["/dav".to_string(), "/dav/v2".to_string()]),
        files: BTreeMap::new(),
        mkcol_paths: Vec::new(),
        return_403_on_existing: true,
        force_409_on_path: None,
        force_403_nonexistent_path: None,
    }));

    let state_h = state.clone();
    let handler: MockHandler = Arc::new(move |req: MockRequest| {
        let st = state_h.clone();
        Box::pin(async move {
            let path = req.path.trim_end_matches('/').to_string();
            let mut guard = st.lock().unwrap();
            match req.method.as_str() {
                "MKCOL" => {
                    guard.mkcol_paths.push(path.clone());
                    // Mount root MUST NOT be MKCOL'd by ensure_parent_dirs; return 403 if it ever is!
                    if path == "/dav" {
                        return MockResponse::new(403, "Forbidden", b"mount root forbidden");
                    }
                    if guard.force_409_on_path.as_deref() == Some(path.as_str()) {
                        return MockResponse::new(409, "Conflict", b"intermediate conflict");
                    }
                    if guard.force_403_nonexistent_path.as_deref() == Some(path.as_str()) {
                        return MockResponse::new(403, "Forbidden", b"read-only dir");
                    }
                    if guard.dirs.contains(&path) {
                        if guard.return_403_on_existing {
                            return MockResponse::new(403, "Forbidden", b"already exists");
                        }
                        return MockResponse::new(405, "Method Not Allowed", b"already exists");
                    }
                    guard.dirs.insert(path);
                    MockResponse::new(201, "Created", b"")
                }
                "PROPFIND" => {
                    if !guard.dirs.contains(&path) {
                        return MockResponse::new(404, "Not Found", b"");
                    }
                    let xml = format!(
                        r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:"><D:response><D:href>{path}/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response></D:multistatus>"#
                    );
                    MockResponse::new(207, "Multi-Status", xml)
                        .header("Content-Type", "application/xml")
                }
                "PUT" => {
                    let parent = path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
                    if !guard.dirs.contains(parent) {
                        return MockResponse::new(409, "Conflict", b"missing parent");
                    }
                    guard.files.insert(path, req.body);
                    MockResponse::new(201, "Created", b"")
                }
                _ => MockResponse::new(405, "Method Not Allowed", b""),
            }
        })
    });

    let (base_url, server_handle) = spawn_mock_http_server(handler).await;
    let mut cfg = WebdavConfig::new(format!("{base_url}/dav"));
    cfg.retry_base_delay_ms = 5;
    let dav = WebdavObjectStore::new(cfg).unwrap();

    // 1. PUT into `/dav/v2/writers/pc1/cursor.json`:
    //    - `/dav` mount root must NEVER receive MKCOL
    //    - `/dav/v2` already exists and returns 403 -> verified via PROPFIND Depth: 0 -> succeeds!
    dav.put("v2/writers/pc1/cursor.json", b"{}".to_vec(), PutOptions::default())
        .await
        .unwrap();
    {
        let mkcols = &state.lock().unwrap().mkcol_paths;
        assert!(
            !mkcols.iter().any(|p| p == "/dav"),
            "ensure_parent_dirs must NEVER issue MKCOL on base_url mount root, saw: {mkcols:?}"
        );
        assert!(mkcols.iter().any(|p| p == "/dav/v2"));
        assert!(mkcols.iter().any(|p| p == "/dav/v2/writers"));
        assert!(mkcols.iter().any(|p| p == "/dav/v2/writers/pc1"));
    }

    // 2. Real 403 Forbidden on a NON-EXISTENT directory must fail with StorageError::Auth!
    state.lock().unwrap().force_403_nonexistent_path = Some("/dav/readonly".to_string());
    let err_403 = dav
        .put("readonly/sub/file.bin", b"x".to_vec(), PutOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err_403, StorageError::Auth(_)),
        "expected StorageError::Auth for real 403 on missing dir, got {err_403:?}"
    );

    // 3. Intermediate 409 Conflict MUST NOT be silently swallowed!
    state.lock().unwrap().force_409_on_path = Some("/dav/broken".to_string());
    let err_409 = dav
        .put("broken/nested/file.bin", b"x".to_vec(), PutOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err_409, StorageError::Transport(ref msg) if msg.contains("MKCOL") && msg.contains("409")),
        "expected MKCOL 409 Transport error (not silently swallowed), got {err_409:?}"
    );

    server_handle.abort();
}

// ---------------------------------------------------------------------------
// 7. P2-3 Regression: Google Drive list_prefix Preserves Newest Duplicate
// ---------------------------------------------------------------------------

#[tokio::test]
async fn gdrive_list_prefix_keeps_newest_duplicate_metadata() {
    let handler: MockHandler = Arc::new(move |req: MockRequest| {
        Box::pin(async move {
            if req.method == "GET" && req.path == "/drive/v3/files" {
                let q = req.query.get("q").cloned().unwrap_or_default();
                if q.contains("name = 'v2'") {
                    return MockResponse::json(
                        200,
                        &serde_json::json!({
                            "files": [{
                                "id": "folder-v2",
                                "name": "v2",
                                "mimeType": "application/vnd.google-apps.folder"
                            }]
                        }),
                    );
                }
                if q.contains("'folder-v2' in parents") {
                    // Drive returns `orderBy=modifiedTime desc` (newest duplicate FIRST, older SECOND)
                    return MockResponse::json(
                        200,
                        &serde_json::json!({
                            "files": [
                                {
                                    "id": "file-newest",
                                    "name": "cursor.json",
                                    "version": "9",
                                    "size": "256",
                                    "mimeType": "application/json",
                                    "modifiedTime": "2026-12-03T12:00:00Z"
                                },
                                {
                                    "id": "file-oldest",
                                    "name": "cursor.json",
                                    "version": "1",
                                    "size": "12",
                                    "mimeType": "application/json",
                                    "modifiedTime": "2026-11-01T00:00:00Z"
                                }
                            ]
                        }),
                    );
                }
            }
            MockResponse::json(200, &serde_json::json!({ "files": [] }))
        })
    });

    let (base_url, server_handle) = spawn_mock_http_server(handler).await;
    let cfg = GoogleDriveConfig {
        space: GdriveSpace::Drive,
        folder_path: String::new(),
        access_token: Some("valid-token".to_string()),
        api_base_url: format!("{base_url}/drive/v3"),
        upload_base_url: format!("{base_url}/upload/drive/v3"),
        retry_base_delay_ms: 5,
        ..Default::default()
    };
    let gdrive = GoogleDriveObjectStore::new(cfg).unwrap();

    let listed = gdrive.list_prefix("v2/").await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].key, "v2/cursor.json");
    assert_eq!(listed[0].size_bytes, 256);
    assert_eq!(listed[0].etag.as_deref(), Some("9"));
    assert_eq!(
        listed[0].last_modified.as_deref(),
        Some("2026-12-03T12:00:00Z")
    );

    server_handle.abort();
}
