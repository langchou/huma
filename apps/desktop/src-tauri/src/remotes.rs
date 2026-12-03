use crate::cli::{
    run_git_checked, run_huma_json, run_huma_json_allow_nonzero, strip_ansi_escapes,
};
use crate::config::{
    clear_remote_credentials as clear_creds_file, has_remote_credentials, has_remote_encryption,
    load_config, load_credentials, now_iso_string, read_json_object, save_credentials,
    update_config, write_json_atomic, CredentialsFile, StoredRemoteCredential,
};
use crate::error::{IpcError, IpcResult};
use crate::paths::{expand_tilde, validate_cli_value, validate_remote_name, HumaPaths};
use crate::types::{
    ClearRemoteCredentialsResponse, ConfigPatch, ConfiguredRemote, ListRemotesResponse,
    MountCloudflareOauthResponse, RemoteQuotaPolicy, RemoteQuotaReport, RemoteRotatePolicy,
    RemoteRotateResult, RemoveRemoteResponse, SetDefaultRemoteResponse, VerifyRemoteResponse,
    CLOUDFLARE_R2_SAFE_CAP_BYTES,
};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use url::Url;

pub fn infer_provider_hint(kind: &str, url: &str, account_id: Option<&str>) -> String {
    match kind {
        "cf-r2" => "cf-r2".to_string(),
        "s3" => {
            if url.starts_with("r2://") || account_id.is_some_and(|s| !s.trim().is_empty()) {
                "r2".to_string()
            } else {
                "s3".to_string()
            }
        }
        "webdav" => "webdav".to_string(),
        "rclone" => "rclone".to_string(),
        "git" => {
            if url.starts_with("file://")
                || url.starts_with('/')
                || url.starts_with("~/")
                || url.starts_with("./")
                || url.starts_with("../")
                || (url.len() >= 3
                    && url.as_bytes()[0].is_ascii_alphabetic()
                    && url.as_bytes()[1] == b':')
            {
                "local-folder".to_string()
            } else {
                "git-remote".to_string()
            }
        }
        other => other.to_string(),
    }
}

fn build_configured_remote(
    name: &str,
    entry: &Value,
    default_remote: Option<&str>,
    creds: &CredentialsFile,
) -> Option<ConfiguredRemote> {
    let url = entry.get("url").and_then(Value::as_str)?.to_string();
    let kind = entry.get("kind").and_then(Value::as_str)?.to_string();
    let endpoint = entry
        .get("endpoint")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let region = entry
        .get("region")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let account_id = entry
        .get("accountId")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let updated_at = entry
        .get("updatedAt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let quota = entry
        .get("quota")
        .and_then(|v| serde_json::from_value::<RemoteQuotaPolicy>(v.clone()).ok());

    let provider_hint = infer_provider_hint(&kind, &url, account_id.as_deref());

    Some(ConfiguredRemote {
        name: name.to_string(),
        url,
        kind,
        provider_hint,
        endpoint,
        region,
        account_id,
        has_stored_credentials: has_remote_credentials(creds, name),
        has_encryption_passphrase: has_remote_encryption(creds, name),
        is_default: default_remote == Some(name),
        updated_at,
        quota,
    })
}

/// Lists configured remotes WITHOUT ever exposing secret credentials or encryption passphrases.
pub fn list_remotes_sync(paths: &HumaPaths) -> IpcResult<ListRemotesResponse> {
    let config = load_config(paths)?;
    let creds = load_credentials(paths).unwrap_or_default();
    let default_remote = config
        .get("defaultRemote")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let mut remotes = Vec::new();
    if let Some(map) = config.get("remotes").and_then(Value::as_object) {
        for (name, entry) in map {
            if let Some(item) =
                build_configured_remote(name, entry, default_remote.as_deref(), &creds)
            {
                remotes.push(item);
            }
        }
    }
    remotes.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(ListRemotesResponse {
        default_remote,
        remotes,
    })
}

/// Normalizes and sanitizes the remote URL for the chosen provider preset, stripping any inline credentials.
pub fn normalize_remote_url_for_provider(provider: &str, raw_url: &str) -> IpcResult<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
    {
        return Err(IpcError::invalid_input("Remote URL cannot be empty or contain control characters."));
    }

    match provider {
        "webdav" => {
            let converted = if let Some(rest) = trimmed.strip_prefix("https://") {
                format!("webdavs://{rest}")
            } else if let Some(rest) = trimmed.strip_prefix("http://") {
                format!("webdav://{rest}")
            } else if trimmed.starts_with("webdavs://") || trimmed.starts_with("webdav://") {
                trimmed.to_string()
            } else {
                format!("webdavs://{trimmed}")
            };

            // Strip any embedded user:pass@ so secrets NEVER hit CLI argv or config.json
            let is_tls = converted.starts_with("webdavs://");
            let http_equiv = if is_tls {
                format!("https://{}", &converted["webdavs://".len()..])
            } else {
                format!("http://{}", &converted["webdav://".len()..])
            };
            let mut parsed = Url::parse(&http_equiv)
                .map_err(|_| IpcError::invalid_input(format!("Invalid WebDAV URL: \"{raw_url}\"")))?;
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            let host = parsed
                .host_str()
                .ok_or_else(|| IpcError::invalid_input("WebDAV URL is missing hostname."))?;
            let port_part = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
            let path = parsed.path().trim_end_matches('/');
            let scheme = if is_tls { "webdavs" } else { "webdav" };
            Ok(format!("{scheme}://{host}{port_part}{path}"))
        }
        "r2" => {
            if trimmed.starts_with("r2://") {
                Ok(trimmed.to_string())
            } else {
                Ok(format!("r2://{}", trimmed.trim_start_matches('/')))
            }
        }
        "cf-r2" => {
            if trimmed.starts_with("cf-r2://") {
                Ok(trimmed.to_string())
            } else {
                Ok(format!("cf-r2://{}", trimmed.trim_start_matches('/')))
            }
        }
        "s3" => {
            if trimmed.starts_with("s3://") {
                Ok(trimmed.to_string())
            } else {
                Ok(format!("s3://{}", trimmed.trim_start_matches('/')))
            }
        }
        "rclone" => {
            if trimmed.starts_with("rclone://") {
                Ok(trimmed.to_string())
            } else {
                Ok(format!("rclone://{}", trimmed.trim_start_matches('/')))
            }
        }
        "local-folder" => {
            let stripped = trimmed.strip_prefix("file://").unwrap_or(trimmed);
            if stripped.starts_with('-') {
                return Err(IpcError::invalid_input(
                    "Local folder path cannot start with '-'.",
                ));
            }
            let expanded = expand_tilde(stripped);
            Ok(expanded.to_string_lossy().into_owned())
        }
        "git-remote" => {
            if trimmed.starts_with('-') {
                return Err(IpcError::invalid_input(
                    "Git remote URL cannot start with '-'.",
                ));
            }
            Ok(trimmed.to_string())
        }
        other => Err(IpcError::invalid_input(format!(
            "Unsupported remote provider preset: \"{other}\""
        ))),
    }
}

pub struct UpsertRemoteParams {
    pub name: String,
    pub mode: String,
    pub provider: String,
    pub url: String,
    pub set_as_default: Option<bool>,
    pub endpoint: Option<String>,
    pub region: Option<String>,
    pub account_id: Option<String>,
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,
    pub session_token: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub bearer_token: Option<String>,
    pub encryption_passphrase: Option<String>,
    pub clear_encryption: Option<bool>,
    pub init_local_bare_repo: Option<bool>,
    pub quota: Option<RemoteQuotaPolicy>,
}

fn trim_opt(opt: Option<String>) -> Option<String> {
    opt.and_then(|s| {
        let t = s.trim().to_string();
        if t.is_empty() {
            None
        } else {
            Some(t)
        }
    })
}

pub async fn upsert_remote(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    params: UpsertRemoteParams,
) -> IpcResult<ConfiguredRemote> {
    if !paths.is_initialized() {
        return Err(IpcError::not_initialized(&paths.home.to_string_lossy()));
    }

    let name = validate_remote_name(&params.name)?;
    let mode = params.mode.trim().to_ascii_lowercase();
    if mode != "add" && mode != "edit" {
        return Err(IpcError::invalid_input(format!(
            "Invalid upsert mode \"{}\": expected \"add\" or \"edit\".",
            params.mode
        )));
    }

    let provider = params.provider.trim().to_ascii_lowercase();
    let sanitized_url = normalize_remote_url_for_provider(&provider, &params.url)?;
    let validated_quota = match params.quota {
        Some(ref policy) => Some(validate_and_normalize_quota_policy(policy)?),
        None => None,
    };

    // For local-folder remotes: automatically bootstrap bare git repo on empty folders!
    if provider == "local-folder" && params.init_local_bare_repo.unwrap_or(true) {
        let local_path = PathBuf::from(&sanitized_url);
        let dir_for_init = local_path.clone();
        tokio::task::spawn_blocking(move || -> IpcResult<()> {
            if !dir_for_init.exists() {
                fs::create_dir_all(&dir_for_init).map_err(|e| {
                    IpcError::io(
                        format!(
                            "Failed to create local remote directory {}",
                            dir_for_init.display()
                        ),
                        e,
                    )
                })?;
            }
            if !dir_for_init.join("HEAD").exists() && !dir_for_init.join(".git").exists() {
                let mut entries = fs::read_dir(&dir_for_init).map_err(|e| {
                    IpcError::io(
                        format!(
                            "Failed to inspect local remote directory {}",
                            dir_for_init.display()
                        ),
                        e,
                    )
                })?;
                if entries.next().transpose().map_err(|e| {
                    IpcError::io(
                        format!(
                            "Failed to inspect local remote directory {}",
                            dir_for_init.display()
                        ),
                        e,
                    )
                })?.is_some() {
                    return Err(IpcError::invalid_input(format!(
                        "Refusing to initialize a bare Git repository in non-empty directory \"{}\". Choose an empty folder or an existing Git repository.",
                        dir_for_init.display()
                    )));
                }
                run_git_checked(&dir_for_init, &["init".to_string(), "--bare".to_string()])?;
            }
            Ok(())
        })
        .await
        .map_err(|e| IpcError::internal(format!("Local folder init task failed: {e}")))??;
    }

    // Snapshot pre-existing credentials before CLI runs (so edit mode can preserve unchanged secrets
    // even if `set-url` clears mismatched transport entries)
    let previous_creds = load_credentials(paths).unwrap_or_default();
    let previous_remote_cred = previous_creds.remotes.get(&name).cloned();

    // Build non-secret CLI arguments ONLY — NEVER pass secrets on CLI argv!
    let endpoint = match trim_opt(params.endpoint) {
        Some(ep) => Some(validate_cli_value(&ep, "endpoint")?),
        None => None,
    };
    let region = match trim_opt(params.region) {
        Some(reg) => Some(validate_cli_value(&reg, "region")?),
        None => None,
    };
    let account_id = match trim_opt(params.account_id) {
        Some(aid) => Some(validate_cli_value(&aid, "accountId")?),
        None => None,
    };

    let subcmd = if mode == "add" { "add" } else { "set-url" };
    let mut cli_args = vec![
        "remote".to_string(),
        subcmd.to_string(),
        name.clone(),
        sanitized_url.clone(),
    ];
    if let Some(ref ep) = endpoint {
        cli_args.push("--endpoint".to_string());
        cli_args.push(ep.clone());
    }
    if let Some(ref reg) = region {
        cli_args.push("--region".to_string());
        cli_args.push(reg.clone());
    }
    if let Some(ref aid) = account_id {
        cli_args.push("--account-id".to_string());
        cli_args.push(aid.clone());
    }

    let _ = run_huma_json(paths.clone(), resource_dir, cli_args).await?;

    // Atomically write secrets directly to 0600 ~/.huma/credentials.json AFTER CLI call
    let access_key_id = trim_opt(params.access_key_id);
    let secret_access_key = trim_opt(params.secret_access_key);
    let session_token = trim_opt(params.session_token);
    let username = trim_opt(params.username);
    let password = trim_opt(params.password);
    let bearer_token = trim_opt(params.bearer_token);
    let encryption_passphrase = trim_opt(params.encryption_passphrase);

    let mut creds = load_credentials(paths).unwrap_or_default();
    let mut creds_dirty = false;

    if provider == "r2" || provider == "s3" {
        let (prev_ak, prev_sk, prev_st) = match &previous_remote_cred {
            Some(StoredRemoteCredential::S3 {
                access_key_id,
                secret_access_key,
                session_token,
                ..
            }) => (
                Some(access_key_id.clone()),
                Some(secret_access_key.clone()),
                session_token.clone(),
            ),
            _ => (None, None, None),
        };
        let final_ak = access_key_id.or(prev_ak);
        let final_sk = secret_access_key.or(prev_sk);
        let final_st = session_token.or(prev_st);

        if let (Some(ak), Some(sk)) = (final_ak, final_sk) {
            creds.remotes.insert(
                name.clone(),
                StoredRemoteCredential::S3 {
                    access_key_id: ak,
                    secret_access_key: sk,
                    session_token: final_st,
                    endpoint: endpoint.clone(),
                    region: region.clone(),
                    account_id: account_id.clone(),
                    encryption_passphrase: None,
                },
            );
            creds_dirty = true;
        }
    } else if provider == "webdav" {
        let (prev_u, prev_p, prev_t) = match &previous_remote_cred {
            Some(StoredRemoteCredential::Webdav {
                username,
                password,
                bearer_token,
                ..
            }) => (username.clone(), password.clone(), bearer_token.clone()),
            _ => (None, None, None),
        };
        let has_new_auth = username.is_some() || password.is_some() || bearer_token.is_some();
        if has_new_auth {
            let final_u = username.or(prev_u);
            let final_p = password.or(prev_p);
            let final_t = bearer_token.or(prev_t);
            creds.remotes.insert(
                name.clone(),
                StoredRemoteCredential::Webdav {
                    username: final_u,
                    password: final_p,
                    bearer_token: final_t,
                    encryption_passphrase: None,
                },
            );
            creds_dirty = true;
        }
    }

    if params.clear_encryption == Some(true) {
        if creds.encryption.remove(&name).is_some() {
            creds_dirty = true;
        }
        if let Some(cred) = creds.remotes.get_mut(&name) {
            match cred {
                StoredRemoteCredential::Webdav {
                    encryption_passphrase,
                    ..
                }
                | StoredRemoteCredential::S3 {
                    encryption_passphrase,
                    ..
                } => {
                    if encryption_passphrase.take().is_some() {
                        creds_dirty = true;
                    }
                }
            }
        }
    } else if let Some(pass) = encryption_passphrase {
        creds.encryption.insert(name.clone(), pass);
        creds_dirty = true;
    }

    if creds_dirty {
        save_credentials(paths, &creds)?;
    }

    if params.set_as_default == Some(true) {
        let patch = ConfigPatch {
            default_remote: Some(Some(name.clone())),
            ..Default::default()
        };
        let _ = update_config(paths, &patch)?;
    }

    if let Some(ref quota_policy) = validated_quota {
        let _ = set_remote_quota_sync(paths, &name, quota_policy)?;
    }

    let listed = list_remotes_sync(paths)?;
    listed
        .remotes
        .into_iter()
        .find(|r| r.name == name)
        .ok_or_else(|| IpcError::internal(format!("Remote \"{name}\" was not found after upsert")))
}

pub async fn remove_remote(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    name: String,
) -> IpcResult<RemoveRemoteResponse> {
    let valid_name = validate_remote_name(&name)?;
    let _ = run_huma_json(
        paths.clone(),
        resource_dir,
        vec![
            "remote".to_string(),
            "remove".to_string(),
            valid_name.clone(),
        ],
    )
    .await?;

    let next_default = load_config(paths)
        .ok()
        .and_then(|c| {
            c.get("defaultRemote")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        });

    Ok(RemoveRemoteResponse {
        removed: valid_name,
        next_default,
    })
}

pub fn set_default_remote_sync(
    paths: &HumaPaths,
    name: &str,
) -> IpcResult<SetDefaultRemoteResponse> {
    let valid_name = validate_remote_name(name)?;
    let config = load_config(paths)?;
    let exists = config
        .get("remotes")
        .and_then(Value::as_object)
        .is_some_and(|m| m.contains_key(&valid_name));
    if !exists {
        return Err(IpcError::not_found(format!(
            "Remote \"{valid_name}\" is not configured."
        )));
    }
    let patch = ConfigPatch {
        default_remote: Some(Some(valid_name.clone())),
        ..Default::default()
    };
    let _ = update_config(paths, &patch)?;
    Ok(SetDefaultRemoteResponse {
        default_remote: valid_name,
    })
}

pub async fn verify_remote(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    name: Option<String>,
) -> IpcResult<VerifyRemoteResponse> {
    let mut args = vec!["remote".to_string(), "verify".to_string()];
    if let Some(n) = name {
        let trimmed = n.trim();
        if !trimmed.is_empty() {
            args.push(validate_remote_name(trimmed)?);
        }
    }
    let (_exit_code, val) = run_huma_json_allow_nonzero(paths.clone(), resource_dir, args).await?;
    Ok(VerifyRemoteResponse {
        remote: val
            .get("remote")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        kind: val
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        url: val
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        ok: val.get("ok").and_then(Value::as_bool).unwrap_or(false),
        message: val
            .get("message")
            .and_then(Value::as_str)
            .map(strip_ansi_escapes),
    })
}

pub fn clear_remote_credentials_sync(
    paths: &HumaPaths,
    name: &str,
) -> IpcResult<ClearRemoteCredentialsResponse> {
    let valid_name = validate_remote_name(name)?;
    let (removed_credentials, removed_passphrase) = clear_creds_file(paths, &valid_name)?;
    Ok(ClearRemoteCredentialsResponse {
        remote: valid_name,
        removed_credentials,
        removed_passphrase,
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn mount_cloudflare_oauth(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    bucket: String,
    prefix: Option<String>,
    remote_name: Option<String>,
    passphrase: Option<String>,
    relogin: Option<bool>,
    pull_after: Option<bool>,
    quota: Option<RemoteQuotaPolicy>,
) -> IpcResult<MountCloudflareOauthResponse> {
    let trimmed_bucket = bucket.trim();
    if trimmed_bucket.is_empty() || trimmed_bucket.starts_with('-') {
        return Err(IpcError::invalid_input("Invalid Cloudflare R2 bucket name."));
    }
    let resolved_remote = match remote_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => validate_remote_name(r)?,
        None => "origin".to_string(),
    };
    let validated_quota = match quota {
        Some(ref policy) => Some(validate_and_normalize_quota_policy(policy)?),
        None => None,
    };

    // Always run mount with --no-pull and WITHOUT passing passphrase on CLI argv!
    let mut args = vec![
        "mount".to_string(),
        "cloudflare".to_string(),
        "--bucket".to_string(),
        trimmed_bucket.to_string(),
        "-r".to_string(),
        resolved_remote.clone(),
        "--no-pull".to_string(),
        "--no-open".to_string(),
    ];
    if let Some(p) = prefix.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--prefix".to_string());
        args.push(validate_cli_value(p, "prefix")?);
    }
    if relogin == Some(true) {
        args.push("--relogin".to_string());
    }

    let val = run_huma_json(paths.clone(), resource_dir.clone(), args).await?;

    // Save encryption passphrase directly to 0600 credentials.json (never via argv!)
    if let Some(pass) = trim_opt(passphrase) {
        let mut creds = load_credentials(paths).unwrap_or_default();
        creds.encryption.insert(resolved_remote.clone(), pass);
        save_credentials(paths, &creds)?;
    }

    if let Some(ref quota_policy) = validated_quota {
        let _ = set_remote_quota_sync(paths, &resolved_remote, quota_policy)?;
    }

    // Perform pull AFTER credentials.json has the passphrase
    if pull_after == Some(true) {
        let _ = run_huma_json(
            paths.clone(),
            resource_dir,
            vec!["pull".to_string(), resolved_remote.clone()],
        )
        .await;
    }

    let remote = list_remotes_sync(paths)?
        .remotes
        .into_iter()
        .find(|r| r.name == resolved_remote)
        .ok_or_else(|| {
            IpcError::internal(format!(
                "Mounted Cloudflare remote \"{resolved_remote}\" not found in config"
            ))
        })?;

    Ok(MountCloudflareOauthResponse {
        bucket: val
            .get("bucket")
            .and_then(Value::as_str)
            .unwrap_or(trimmed_bucket)
            .to_string(),
        bucket_created: val
            .get("bucketCreated")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        authenticated_via_browser: val
            .get("authenticatedViaBrowser")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        remote,
    })
}

// ---------------------------------------------------------------------------
// Remote Quota Policy, Estimation & 3-Stage Rotation
// ---------------------------------------------------------------------------

pub fn validate_and_normalize_quota_policy(
    policy: &RemoteQuotaPolicy,
) -> IpcResult<RemoteQuotaPolicy> {
    let preset = match policy.preset.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some("r2-free") => Some("r2-free".to_string()),
        Some("custom") => Some("custom".to_string()),
        Some("unlimited") => Some("unlimited".to_string()),
        Some(other) => {
            return Err(IpcError::invalid_input(format!(
                "Invalid quota preset \"{other}\". Expected \"r2-free\", \"custom\", or \"unlimited\"."
            )));
        }
        None => None,
    };

    if let Some(max_bytes) = policy.max_bytes {
        if max_bytes == 0 {
            return Err(IpcError::invalid_input("maxBytes must be greater than 0."));
        }
    }

    if let Some(warn_percent) = policy.warn_percent {
        if !(10..=99).contains(&warn_percent) {
            return Err(IpcError::invalid_input(
                "warnPercent must be between 10 and 99.",
            ));
        }
    }

    let on_exceed = match policy
        .on_exceed
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some("rotate") => Some("rotate".to_string()),
        Some("block") => Some("block".to_string()),
        Some("warn") => Some("warn".to_string()),
        Some(other) => {
            return Err(IpcError::invalid_input(format!(
                "Invalid onExceed policy \"{other}\". Expected \"rotate\", \"block\", or \"warn\"."
            )));
        }
        None => None,
    };

    let rotate = if let Some(ref rot) = policy.rotate {
        if let Some(keep) = rot.keep_recent_bundles {
            if !(1..=50).contains(&keep) {
                return Err(IpcError::invalid_input(
                    "keepRecentBundles must be between 1 and 50.",
                ));
            }
        }
        if let Some(target) = rot.target_percent {
            if !(20..=95).contains(&target) {
                return Err(IpcError::invalid_input(
                    "targetPercent must be between 20 and 95.",
                ));
            }
        }
        if let Some(days) = rot.max_age_days {
            if !(1..=3650).contains(&days) {
                return Err(IpcError::invalid_input(
                    "maxAgeDays must be between 1 and 3650.",
                ));
            }
        }
        Some(rot.clone())
    } else {
        None
    };

    let mut normalized = RemoteQuotaPolicy {
        preset: preset.clone(),
        max_bytes: policy.max_bytes,
        warn_percent: policy.warn_percent,
        on_exceed,
        rotate,
    };

    match preset.as_deref() {
        Some("r2-free") => {
            if normalized.max_bytes.is_none() {
                normalized.max_bytes = Some(CLOUDFLARE_R2_SAFE_CAP_BYTES);
            }
            if normalized.warn_percent.is_none() {
                normalized.warn_percent = Some(80);
            }
            if normalized.on_exceed.is_none() {
                normalized.on_exceed = Some("rotate".to_string());
            }
            let rot = normalized.rotate.get_or_insert_with(RemoteRotatePolicy::default);
            rot.compact_bundles.get_or_insert(true);
            rot.keep_recent_bundles.get_or_insert(2);
            rot.prune_orphan_blobs.get_or_insert(true);
            rot.evict_oldest_blobs.get_or_insert(false);
            rot.target_percent.get_or_insert(80);
        }
        Some("unlimited") => {
            normalized.max_bytes = None;
        }
        _ => {}
    }

    Ok(normalized)
}

pub fn set_remote_quota_sync(
    paths: &HumaPaths,
    remote_name: &str,
    policy: &RemoteQuotaPolicy,
) -> IpcResult<RemoteQuotaPolicy> {
    if !paths.config_path.is_file() {
        return Err(IpcError::not_initialized(&paths.home.to_string_lossy()));
    }
    let valid_name = validate_remote_name(remote_name)?;
    let normalized = validate_and_normalize_quota_policy(policy)?;

    let mut root = read_json_object(&paths.config_path)?;
    let remotes_map = root
        .get_mut("remotes")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            IpcError::not_found(format!("Remote \"{valid_name}\" is not configured."))
        })?;
    let remote_obj = remotes_map
        .get_mut(&valid_name)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            IpcError::not_found(format!("Remote \"{valid_name}\" is not configured."))
        })?;

    let now = now_iso_string();
    remote_obj.insert("quota".to_string(), serde_json::to_value(&normalized)?);
    remote_obj.insert("updatedAt".to_string(), Value::String(now.clone()));
    root.insert("updatedAt".to_string(), Value::String(now));

    write_json_atomic(&paths.config_path, &Value::Object(root), 0o644)?;
    Ok(normalized)
}

pub fn build_remote_quota_args(remote_name: Option<&str>) -> IpcResult<Vec<String>> {
    let mut args = vec!["remote".to_string(), "quota".to_string()];
    if let Some(raw) = remote_name.map(str::trim).filter(|s| !s.is_empty()) {
        args.push(validate_remote_name(raw)?);
    }
    Ok(args)
}

pub async fn get_remote_quota(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    remote_name: Option<String>,
) -> IpcResult<RemoteQuotaReport> {
    if !paths.is_initialized() {
        return Err(IpcError::not_initialized(&paths.home.to_string_lossy()));
    }
    let args = build_remote_quota_args(remote_name.as_deref())?;
    let val = run_huma_json(paths.clone(), resource_dir, args).await?;
    serde_json::from_value(val).map_err(|e| {
        IpcError::with_detail(
            "PARSE_ERROR",
            "Failed to parse remote quota report from huma CLI",
            e.to_string(),
        )
    })
}

#[allow(clippy::too_many_arguments)]
pub fn build_remote_rotate_args(
    remote_name: Option<&str>,
    dry_run: Option<bool>,
    compact_bundles: Option<bool>,
    prune_orphans: Option<bool>,
    evict_oldest_blobs: Option<bool>,
    max_age_days: Option<u64>,
    keep_bundles: Option<u64>,
    target_percent: Option<u64>,
) -> IpcResult<Vec<String>> {
    let mut args = vec!["remote".to_string(), "rotate".to_string()];
    if let Some(raw) = remote_name.map(str::trim).filter(|s| !s.is_empty()) {
        args.push(validate_remote_name(raw)?);
    }
    if dry_run == Some(true) {
        args.push("--dry-run".to_string());
    }
    match compact_bundles {
        Some(true) => args.push("--compact-bundles".to_string()),
        Some(false) => args.push("--no-compact-bundles".to_string()),
        None => {}
    }
    match prune_orphans {
        Some(true) => args.push("--prune-orphans".to_string()),
        Some(false) => args.push("--no-prune-orphans".to_string()),
        None => {}
    }
    match evict_oldest_blobs {
        Some(true) => args.push("--evict-oldest-blobs".to_string()),
        Some(false) => args.push("--no-evict-oldest-blobs".to_string()),
        None => {}
    }
    if let Some(days) = max_age_days {
        if !(1..=3650).contains(&days) {
            return Err(IpcError::invalid_input(
                "maxAgeDays must be between 1 and 3650.",
            ));
        }
        args.push("--max-age-days".to_string());
        args.push(days.to_string());
    }
    if let Some(keep) = keep_bundles {
        if !(1..=50).contains(&keep) {
            return Err(IpcError::invalid_input(
                "keepBundles must be between 1 and 50.",
            ));
        }
        args.push("--keep-bundles".to_string());
        args.push(keep.to_string());
    }
    if let Some(target) = target_percent {
        if !(20..=95).contains(&target) {
            return Err(IpcError::invalid_input(
                "targetPercent must be between 20 and 95.",
            ));
        }
        args.push("--target-percent".to_string());
        args.push(target.to_string());
    }
    Ok(args)
}

#[allow(clippy::too_many_arguments)]
pub async fn rotate_remote(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    remote_name: Option<String>,
    dry_run: Option<bool>,
    compact_bundles: Option<bool>,
    prune_orphans: Option<bool>,
    evict_oldest_blobs: Option<bool>,
    max_age_days: Option<u64>,
    keep_bundles: Option<u64>,
    target_percent: Option<u64>,
) -> IpcResult<RemoteRotateResult> {
    if !paths.is_initialized() {
        return Err(IpcError::not_initialized(&paths.home.to_string_lossy()));
    }
    let args = build_remote_rotate_args(
        remote_name.as_deref(),
        dry_run,
        compact_bundles,
        prune_orphans,
        evict_oldest_blobs,
        max_age_days,
        keep_bundles,
        target_percent,
    )?;
    let val = run_huma_json(paths.clone(), resource_dir, args).await?;
    serde_json::from_value(val).map_err(|e| {
        IpcError::with_detail(
            "PARSE_ERROR",
            "Failed to parse remote rotate result from huma CLI",
            e.to_string(),
        )
    })
}
