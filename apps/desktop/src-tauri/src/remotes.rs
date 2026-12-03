use crate::cli::{
    run_git_checked, run_huma_json, run_huma_json_allow_nonzero, run_huma_json_with_env,
    strip_ansi_escapes,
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
    MountCloudflareOauthResponse, MountGoogleDriveOauthInput, MountGoogleDriveOauthResponse,
    RemoteQuotaPolicy, RemoteQuotaReport, RemoteRotatePolicy, RemoteRotateResult,
    RemoveRemoteResponse, SetDefaultRemoteResponse, UpsertRemoteInput, VerifyRemoteResponse,
    CLOUDFLARE_R2_SAFE_CAP_BYTES, GOOGLE_DRIVE_SAFE_CAP_BYTES,
};
use serde_json::{Map, Value};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;
use url::Url;

pub const GOOGLE_DRIVE_OAUTH_TIMEOUT_SECS: u64 = 240;

pub type UpsertRemoteParams = UpsertRemoteInput;

fn is_rclone_gdrive_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.len() < "rclone://".len()
        || !trimmed[.."rclone://".len()].eq_ignore_ascii_case("rclone://")
    {
        return false;
    }
    let rest = &trimmed["rclone://".len()..];
    let remote_name = rest.split(['/', ':']).next().unwrap_or("").trim();
    remote_name.eq_ignore_ascii_case("huma-gdrive")
}

pub fn infer_provider_hint(kind: &str, url: &str, account_id: Option<&str>) -> String {
    match kind {
        "cf-r2" => "cf-r2".to_string(),
        "gdrive" => "gdrive".to_string(),
        "s3" => {
            if url.starts_with("r2://") || account_id.is_some_and(|s| !s.trim().is_empty()) {
                "r2".to_string()
            } else {
                "s3".to_string()
            }
        }
        "webdav" => "webdav".to_string(),
        "rclone" => {
            if is_rclone_gdrive_url(url) {
                "gdrive".to_string()
            } else {
                "rclone".to_string()
            }
        }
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

    let mut provider_hint = infer_provider_hint(&kind, &url, account_id.as_deref());
    if kind == "rclone"
        && quota
            .as_ref()
            .and_then(|q| q.preset.as_deref())
            == Some("gdrive-free")
    {
        provider_hint = "gdrive".to_string();
    }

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

const GIT_REMOTE_UNSUPPORTED_MSG: &str =
    "Git repositories are not supported as cloud upload remotes. Use Cloudflare R2, Google Drive, S3, WebDAV, rclone, or a local synced folder instead.";

fn looks_like_remote_git_url(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("ssh://")
        || lower.starts_with("git://")
        || lower.starts_with("git@")
}

/// Normalizes and sanitizes the remote URL for the chosen provider preset, stripping any inline credentials.
pub fn normalize_remote_url_for_provider(provider: &str, raw_url: &str) -> IpcResult<String> {
    if raw_url.contains('\0') || raw_url.contains('\n') || raw_url.contains('\r') {
        return Err(IpcError::invalid_input(
            "Remote URL cannot be empty or contain control characters.",
        ));
    }
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(IpcError::invalid_input(
            "Remote URL cannot be empty or contain control characters.",
        ));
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
        "gdrive" => normalize_gdrive_url(raw_url),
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
            if looks_like_remote_git_url(trimmed) {
                return Err(IpcError::invalid_input(GIT_REMOTE_UNSUPPORTED_MSG));
            }
            let stripped = trimmed.strip_prefix("file://").unwrap_or(trimmed);
            if stripped.starts_with('-') {
                return Err(IpcError::invalid_input(
                    "Local folder path cannot start with '-'.",
                ));
            }
            let expanded = expand_tilde(stripped);
            Ok(expanded.to_string_lossy().into_owned())
        }
        "git-remote" | "git" => Err(IpcError::invalid_input(GIT_REMOTE_UNSUPPORTED_MSG)),
        other => {
            if looks_like_remote_git_url(trimmed) {
                return Err(IpcError::invalid_input(GIT_REMOTE_UNSUPPORTED_MSG));
            }
            Err(IpcError::invalid_input(format!(
                "Unsupported remote provider preset: \"{other}\""
            )))
        }
    }
}

fn normalize_gdrive_url(raw: &str) -> IpcResult<String> {
    if raw.chars().any(char::is_control) {
        return Err(IpcError::invalid_input(
            "Google Drive URL cannot contain control characters.",
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(IpcError::invalid_input(
            "Google Drive URL must specify a folder name, appDataFolder, or folder/<id>.",
        ));
    }

    let (had_scheme, rest) = if trimmed.len() >= "gdrive://".len()
        && trimmed[.."gdrive://".len()].eq_ignore_ascii_case("gdrive://")
    {
        (true, &trimmed["gdrive://".len()..])
    } else if trimmed.contains("://") {
        return Err(IpcError::invalid_input(format!(
            "Invalid Google Drive URL scheme: \"{trimmed}\". Expected gdrive:// or a folder name."
        )));
    } else {
        (false, trimmed)
    };

    if !had_scheme && rest.starts_with('-') {
        return Err(IpcError::invalid_input(
            "Google Drive folder name cannot start with '-'.",
        ));
    }

    if rest.contains('\\') {
        return Err(IpcError::invalid_input(
            "Google Drive path cannot contain backslashes.",
        ));
    }

    let cleaned = rest.trim().trim_matches('/');
    if cleaned.is_empty() {
        return Err(IpcError::invalid_input(
            "Google Drive URL must specify a folder name, appDataFolder, or folder/<id>.",
        ));
    }

    let mut segments: Vec<&str> = Vec::new();
    for seg in cleaned.split('/') {
        let seg_trimmed = seg.trim();
        if seg_trimmed.is_empty() || seg_trimmed == "." || seg_trimmed == ".." {
            return Err(IpcError::invalid_input(format!(
                "Invalid Google Drive path segment in \"{trimmed}\"."
            )));
        }
        segments.push(seg_trimmed);
    }

    if segments[0] == "folder" {
        if segments.len() < 2 {
            return Err(IpcError::invalid_input(
                "Google Drive folder ID URL must be in the form gdrive://folder/<id>.",
            ));
        }
        let folder_id = segments[1];
        if folder_id.is_empty()
            || folder_id.starts_with('-')
            || !folder_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            return Err(IpcError::invalid_input(format!(
                "Invalid Google Drive folder ID \"{folder_id}\"."
            )));
        }
    }

    Ok(format!("gdrive://{}", segments.join("/")))
}

fn provider_to_remote_kind(provider: &str) -> IpcResult<&'static str> {
    match provider {
        "cf-r2" => Ok("cf-r2"),
        "gdrive" => Ok("gdrive"),
        "r2" | "s3" => Ok("s3"),
        "webdav" => Ok("webdav"),
        "rclone" => Ok("rclone"),
        "local-folder" => Ok("git"),
        "git-remote" | "git" => Err(IpcError::invalid_input(GIT_REMOTE_UNSUPPORTED_MSG)),
        other => Err(IpcError::invalid_input(format!(
            "Unsupported remote provider preset: \"{other}\""
        ))),
    }
}

fn validate_secret_value(raw: &str, label: &str) -> IpcResult<String> {
    if raw.contains('\0')
        || raw.contains('\r')
        || raw.contains('\n')
        || raw.chars().any(char::is_control)
    {
        return Err(IpcError::invalid_input(format!(
            "{label} cannot contain control characters."
        )));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(IpcError::invalid_input(format!("{label} cannot be empty.")));
    }
    Ok(trimmed.to_string())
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

fn trim_and_validate_secret_opt(opt: Option<String>, label: &str) -> IpcResult<Option<String>> {
    match opt {
        Some(raw) => {
            if raw.contains('\0')
                || raw.contains('\r')
                || raw.contains('\n')
                || raw.chars().any(char::is_control)
            {
                return Err(IpcError::invalid_input(format!(
                    "{label} cannot contain control characters."
                )));
            }
            if raw.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(validate_secret_value(&raw, label)?))
            }
        }
        None => Ok(None),
    }
}

/// Atomically adds or updates a remote in `config.json` and stores any transport secrets or
/// encryption passphrases strictly in `0600` `credentials.json` (never in `config.json` or argv).
pub fn upsert_remote_sync(
    paths: &HumaPaths,
    params: UpsertRemoteInput,
) -> IpcResult<ConfiguredRemote> {
    if !paths.config_path.is_file() {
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
    let kind = provider_to_remote_kind(&provider)?;
    let sanitized_url = normalize_remote_url_for_provider(&provider, &params.url)?;
    let validated_quota = match params.quota {
        Some(ref policy) => Some(validate_and_normalize_quota_policy(policy)?),
        None => None,
    };

    // Validate non-secret routing fields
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

    // Validate secret inputs BEFORE mutating config.json or git remotes
    let access_key_id = trim_and_validate_secret_opt(params.access_key_id, "accessKeyId")?;
    let secret_access_key =
        trim_and_validate_secret_opt(params.secret_access_key, "secretAccessKey")?;
    let session_token = trim_and_validate_secret_opt(params.session_token, "sessionToken")?;
    let username = trim_and_validate_secret_opt(params.username, "username")?;
    let password = trim_and_validate_secret_opt(params.password, "password")?;
    let bearer_token = trim_and_validate_secret_opt(params.bearer_token, "bearerToken")?;
    let client_id = trim_and_validate_secret_opt(params.client_id, "clientId")?;
    let client_secret = trim_and_validate_secret_opt(params.client_secret, "clientSecret")?;
    let refresh_token = trim_and_validate_secret_opt(params.refresh_token, "refreshToken")?;
    let access_token = trim_and_validate_secret_opt(params.access_token, "accessToken")?;
    let account_email = trim_and_validate_secret_opt(params.account_email, "accountEmail")?;
    let root_folder_id = trim_and_validate_secret_opt(params.root_folder_id, "rootFolderId")?;
    let encryption_passphrase =
        trim_and_validate_secret_opt(params.encryption_passphrase, "encryptionPassphrase")?;

    // For local-folder remotes: automatically bootstrap bare git repo on empty folders!
    if provider == "local-folder" && params.init_local_bare_repo.unwrap_or(true) {
        let dir_for_init = PathBuf::from(&sanitized_url);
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
            if entries
                .next()
                .transpose()
                .map_err(|e| {
                    IpcError::io(
                        format!(
                            "Failed to inspect local remote directory {}",
                            dir_for_init.display()
                        ),
                        e,
                    )
                })?
                .is_some()
            {
                return Err(IpcError::invalid_input(format!(
                    "Refusing to initialize a bare Git repository in non-empty directory \"{}\". Choose an empty folder or an existing Git repository.",
                    dir_for_init.display()
                )));
            }
            run_git_checked(&dir_for_init, &["init".to_string(), "--bare".to_string()])?;
        }
    }

    let mut root = read_json_object(&paths.config_path)?;
    let prev_entry = root
        .get("remotes")
        .and_then(Value::as_object)
        .and_then(|m| m.get(&name))
        .cloned();

    if mode == "add" && prev_entry.is_some() {
        return Err(IpcError::invalid_input(format!(
            "Remote \"{name}\" already exists. Edit the existing remote instead."
        )));
    }

    let prev_kind = prev_entry
        .as_ref()
        .and_then(|e| e.get("kind"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let prev_quota = prev_entry.as_ref().and_then(|e| e.get("quota")).cloned();

    // Sync underlying git remote in ~/.huma/repo when the repository is initialized
    if paths.repo_dir.join(".git").exists() {
        let existing_git_remotes = run_git_checked(&paths.repo_dir, &["remote".to_string()])?;
        let has_git_remote = existing_git_remotes.lines().any(|line| line.trim() == name);
        if kind == "git" {
            let git_subcmd = if has_git_remote { "set-url" } else { "add" };
            run_git_checked(
                &paths.repo_dir,
                &[
                    "remote".to_string(),
                    git_subcmd.to_string(),
                    name.clone(),
                    sanitized_url.clone(),
                ],
            )?;
        } else if has_git_remote {
            let _ = run_git_checked(
                &paths.repo_dir,
                &["remote".to_string(), "remove".to_string(), name.clone()],
            );
        }
    }

    // Build non-secret config.json remote entry ONLY — secrets NEVER touch config.json!
    let now = now_iso_string();
    let mut entry_obj = Map::new();
    entry_obj.insert("url".to_string(), Value::String(sanitized_url));
    entry_obj.insert("kind".to_string(), Value::String(kind.to_string()));
    if kind == "s3" {
        if let Some(ref ep) = endpoint {
            entry_obj.insert("endpoint".to_string(), Value::String(ep.clone()));
        }
        if let Some(ref reg) = region {
            entry_obj.insert("region".to_string(), Value::String(reg.clone()));
        }
        if let Some(ref aid) = account_id {
            entry_obj.insert("accountId".to_string(), Value::String(aid.clone()));
        }
    }
    if let Some(ref quota_policy) = validated_quota {
        entry_obj.insert("quota".to_string(), serde_json::to_value(quota_policy)?);
    } else if mode == "edit" {
        if let Some(existing_quota) = prev_quota {
            entry_obj.insert("quota".to_string(), existing_quota);
        }
    }
    entry_obj.insert("updatedAt".to_string(), Value::String(now.clone()));

    let mut remotes_map = root
        .get("remotes")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    remotes_map.insert(name.clone(), Value::Object(entry_obj));
    root.insert("remotes".to_string(), Value::Object(remotes_map));

    let current_default_is_unset = root
        .get("defaultRemote")
        .and_then(Value::as_str)
        .map(str::trim)
        .map_or(true, str::is_empty);
    if params.set_as_default == Some(true) || (mode == "add" && current_default_is_unset) {
        root.insert("defaultRemote".to_string(), Value::String(name.clone()));
    }
    root.insert("updatedAt".to_string(), Value::String(now));
    write_json_atomic(&paths.config_path, &Value::Object(root), 0o644)?;

    // Atomically merge & persist transport credentials + E2EE passphrase in 0600 credentials.json
    let mut creds = load_credentials(paths).unwrap_or_default();
    let mut creds_dirty = false;

    let kind_changed = prev_kind.as_deref().is_some_and(|pk| pk != kind);
    let previous_remote_cred = if kind_changed {
        if creds.remotes.remove(&name).is_some() {
            creds_dirty = true;
        }
        if creds.encryption.remove(&name).is_some() {
            creds_dirty = true;
        }
        None
    } else {
        creds.remotes.get(&name).cloned()
    };

    if kind == "s3" {
        let (prev_ak, prev_sk, prev_st, prev_enc) = match &previous_remote_cred {
            Some(StoredRemoteCredential::S3 {
                access_key_id,
                secret_access_key,
                session_token,
                encryption_passphrase,
                ..
            }) => (
                Some(access_key_id.clone()),
                Some(secret_access_key.clone()),
                session_token.clone(),
                encryption_passphrase.clone(),
            ),
            _ => (None, None, None, None),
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
                    encryption_passphrase: prev_enc,
                },
            );
            creds_dirty = true;
        }
    } else if kind == "webdav" {
        let (prev_u, prev_p, prev_t, prev_enc) = match &previous_remote_cred {
            Some(StoredRemoteCredential::Webdav {
                username,
                password,
                bearer_token,
                encryption_passphrase,
            }) => (
                username.clone(),
                password.clone(),
                bearer_token.clone(),
                encryption_passphrase.clone(),
            ),
            _ => (None, None, None, None),
        };
        let has_new_auth = username.is_some() || password.is_some() || bearer_token.is_some();
        if has_new_auth {
            creds.remotes.insert(
                name.clone(),
                StoredRemoteCredential::Webdav {
                    username: username.or(prev_u),
                    password: password.or(prev_p),
                    bearer_token: bearer_token.or(prev_t),
                    encryption_passphrase: prev_enc,
                },
            );
            creds_dirty = true;
        }
    } else if kind == "gdrive" {
        let has_new_gdrive = client_id.is_some()
            || client_secret.is_some()
            || refresh_token.is_some()
            || access_token.is_some()
            || account_email.is_some()
            || root_folder_id.is_some();
        if has_new_gdrive {
            let (
                prev_cid,
                prev_csec,
                prev_rt,
                prev_at,
                prev_at_exp,
                prev_email,
                prev_root_id,
                prev_enc,
            ) = match &previous_remote_cred {
                Some(StoredRemoteCredential::Gdrive {
                    client_id,
                    client_secret,
                    refresh_token,
                    access_token,
                    access_token_expires_at,
                    account_email,
                    root_folder_id,
                    encryption_passphrase,
                }) => (
                    client_id.clone(),
                    client_secret.clone(),
                    refresh_token.clone(),
                    access_token.clone(),
                    access_token_expires_at.clone(),
                    account_email.clone(),
                    root_folder_id.clone(),
                    encryption_passphrase.clone(),
                ),
                _ => (None, None, None, None, None, None, None, None),
            };
            let client_id_changed = match (&client_id, &prev_cid) {
                (Some(new_cid), Some(old_cid)) => new_cid != old_cid,
                _ => false,
            };
            let refresh_token_provided = refresh_token.is_some();
            let token_replaced =
                access_token.is_some() || refresh_token_provided || client_id_changed;
            let next_client_secret = if client_id_changed {
                client_secret
            } else {
                client_secret.or(prev_csec)
            };
            let next_refresh_token = if client_id_changed {
                refresh_token
            } else {
                refresh_token.or(prev_rt)
            };
            let next_access_token = if access_token.is_some() {
                access_token
            } else if refresh_token_provided || client_id_changed {
                None
            } else {
                prev_at
            };
            creds.remotes.insert(
                name.clone(),
                StoredRemoteCredential::Gdrive {
                    client_id: client_id.or(prev_cid),
                    client_secret: next_client_secret,
                    refresh_token: next_refresh_token,
                    access_token: next_access_token,
                    access_token_expires_at: if token_replaced { None } else { prev_at_exp },
                    account_email: account_email.or(prev_email),
                    root_folder_id: root_folder_id.or(prev_root_id),
                    encryption_passphrase: prev_enc,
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
                }
                | StoredRemoteCredential::Gdrive {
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

    let listed = list_remotes_sync(paths)?;
    listed
        .remotes
        .into_iter()
        .find(|r| r.name == name)
        .ok_or_else(|| IpcError::internal(format!("Remote \"{name}\" was not found after upsert")))
}

pub async fn upsert_remote(
    paths: &HumaPaths,
    _resource_dir: Option<PathBuf>,
    params: UpsertRemoteParams,
) -> IpcResult<ConfiguredRemote> {
    if !paths.is_initialized() {
        return Err(IpcError::not_initialized(&paths.home.to_string_lossy()));
    }
    let paths_owned = paths.clone();
    tokio::task::spawn_blocking(move || upsert_remote_sync(&paths_owned, params))
        .await
        .map_err(|e| IpcError::internal(format!("upsert_remote task failed: {e}")))?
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountGoogleDriveCommandSpec {
    pub remote_name: String,
    pub folder: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Validates inputs and builds the safe CLI argv + secret env pairs for `huma remote mount-gdrive`.
/// Secrets (`client_secret`, `passphrase`) are NEVER placed in `args` — ONLY in `env`.
pub fn build_mount_google_drive_command(
    input: &MountGoogleDriveOauthInput,
) -> IpcResult<MountGoogleDriveCommandSpec> {
    let remote_name = match input
        .remote_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(r) => validate_remote_name(r)?,
        None => "origin".to_string(),
    };

    let mut app_data = input.app_data.unwrap_or(false);
    if let Some(raw) = input.folder.as_deref() {
        if raw.chars().any(char::is_control) {
            return Err(IpcError::invalid_input(
                "Google Drive folder cannot contain control characters.",
            ));
        }
    }
    let raw_folder = input
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (folder_arg, display_folder) = if app_data {
        match raw_folder {
            None => (None, "appDataFolder".to_string()),
            Some(raw) => {
                let normalized = normalize_gdrive_url(raw)?;
                let stripped = normalized.strip_prefix("gdrive://").unwrap_or(&normalized);
                if stripped == "appDataFolder" {
                    (None, "appDataFolder".to_string())
                } else if let Some(subpath) = stripped.strip_prefix("appDataFolder/") {
                    if subpath.starts_with('-') {
                        return Err(IpcError::invalid_input(
                            "Google Drive folder cannot start with '-'.",
                        ));
                    }
                    (
                        Some(subpath.to_string()),
                        format!("appDataFolder/{subpath}"),
                    )
                } else {
                    if stripped.starts_with('-') {
                        return Err(IpcError::invalid_input(
                            "Google Drive folder cannot start with '-'.",
                        ));
                    }
                    (
                        Some(stripped.to_string()),
                        format!("appDataFolder/{stripped}"),
                    )
                }
            }
        }
    } else {
        let candidate = raw_folder.unwrap_or("HumaSync");
        let normalized = normalize_gdrive_url(candidate)?;
        let stripped = normalized.strip_prefix("gdrive://").unwrap_or(&normalized);
        if stripped == "appDataFolder" {
            app_data = true;
            (None, "appDataFolder".to_string())
        } else if let Some(subpath) = stripped.strip_prefix("appDataFolder/") {
            if subpath.starts_with('-') {
                return Err(IpcError::invalid_input(
                    "Google Drive folder cannot start with '-'.",
                ));
            }
            app_data = true;
            (
                Some(subpath.to_string()),
                format!("appDataFolder/{subpath}"),
            )
        } else {
            if stripped.starts_with('-') {
                return Err(IpcError::invalid_input(
                    "Google Drive folder cannot start with '-'.",
                ));
            }
            (Some(stripped.to_string()), stripped.to_string())
        }
    };

    let client_id = match input.client_id.as_deref() {
        Some(raw) => {
            if raw.contains('\0')
                || raw.contains('\r')
                || raw.contains('\n')
                || raw.chars().any(|c| c.is_control() && !c.is_whitespace())
            {
                return Err(IpcError::invalid_input(
                    "clientId cannot contain control characters.",
                ));
            }
            if raw.trim().is_empty() {
                None
            } else {
                Some(validate_cli_value(raw, "clientId")?)
            }
        }
        None => None,
    };

    let client_secret =
        trim_and_validate_secret_opt(input.client_secret.clone(), "clientSecret")?;
    let passphrase = trim_and_validate_secret_opt(input.passphrase.clone(), "passphrase")?;

    let mut args = vec!["remote".to_string(), "mount-gdrive".to_string()];
    if let Some(folder) = folder_arg {
        args.push(folder);
    }
    args.push("--name".to_string());
    args.push(remote_name.clone());

    if let Some(cid) = client_id {
        args.push("--client-id".to_string());
        args.push(cid);
    }
    if app_data {
        args.push("--app-data".to_string());
    }
    if input.relogin == Some(true) {
        args.push("--relogin".to_string());
    }
    if input.apply_free_tier_cap == Some(true) {
        args.push("--preset".to_string());
        args.push("gdrive-free".to_string());
    }

    let mut env: Vec<(String, String)> = Vec::new();
    if let Some(secret) = client_secret {
        env.push(("HUMA_GDRIVE_CLIENT_SECRET".to_string(), secret));
    }
    if let Some(pass) = passphrase {
        env.push(("HUMA_REMOTE_PASSPHRASE".to_string(), pass));
    }

    Ok(MountGoogleDriveCommandSpec {
        remote_name,
        folder: display_folder,
        args,
        env,
    })
}

pub async fn mount_google_drive_oauth(
    paths: &HumaPaths,
    resource_dir: Option<PathBuf>,
    input: MountGoogleDriveOauthInput,
) -> IpcResult<MountGoogleDriveOauthResponse> {
    let spec = build_mount_google_drive_command(&input)?;
    let validated_passphrase =
        trim_and_validate_secret_opt(input.passphrase.clone(), "passphrase")?;

    let val = run_huma_json_with_env(
        paths.clone(),
        resource_dir,
        spec.args,
        spec.env,
        Duration::from_secs(GOOGLE_DRIVE_OAUTH_TIMEOUT_SECS),
    )
    .await?;

    // Ensure E2EE passphrase is saved strictly to 0600 credentials.json even if CLI didn't write it
    if let Some(pass) = validated_passphrase {
        let mut creds = load_credentials(paths).unwrap_or_default();
        if !has_remote_encryption(&creds, &spec.remote_name) {
            creds.encryption.insert(spec.remote_name.clone(), pass);
            save_credentials(paths, &creds)?;
        }
    }

    // Ensure free-tier quota preference is aligned with the user's checkbox
    if input.apply_free_tier_cap == Some(true) {
        let current = list_remotes_sync(paths)?
            .remotes
            .into_iter()
            .find(|r| r.name == spec.remote_name);
        if current.as_ref().and_then(|r| r.quota.as_ref()).is_none() {
            let _ = set_remote_quota_sync(
                paths,
                &spec.remote_name,
                &RemoteQuotaPolicy {
                    preset: Some("gdrive-free".to_string()),
                    ..Default::default()
                },
            )?;
        }
    } else if input.apply_free_tier_cap == Some(false) {
        let current = list_remotes_sync(paths)?
            .remotes
            .into_iter()
            .find(|r| r.name == spec.remote_name);
        if current
            .as_ref()
            .and_then(|r| r.quota.as_ref())
            .and_then(|q| q.preset.as_deref())
            == Some("gdrive-free")
        {
            let _ = set_remote_quota_sync(
                paths,
                &spec.remote_name,
                &RemoteQuotaPolicy {
                    preset: Some("unlimited".to_string()),
                    ..Default::default()
                },
            )?;
        }
    }

    let remote = list_remotes_sync(paths)?
        .remotes
        .into_iter()
        .find(|r| r.name == spec.remote_name)
        .ok_or_else(|| {
            IpcError::internal(format!(
                "Mounted Google Drive remote \"{}\" not found in config",
                spec.remote_name
            ))
        })?;

    let folder = val
        .get("folder")
        .and_then(Value::as_str)
        .map(strip_ansi_escapes)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| spec.folder.clone());

    let account_email = val
        .get("accountEmail")
        .or_else(|| val.get("email"))
        .and_then(Value::as_str)
        .map(strip_ansi_escapes)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            load_credentials(paths).ok().and_then(|creds| {
                match creds.remotes.get(&spec.remote_name) {
                    Some(StoredRemoteCredential::Gdrive { account_email, .. }) => account_email
                        .as_deref()
                        .map(strip_ansi_escapes)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                    _ => None,
                }
            })
        });

    let authenticated_via_browser = val
        .get("authenticatedViaBrowser")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let message = val
        .get("message")
        .and_then(Value::as_str)
        .map(strip_ansi_escapes)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| match account_email.as_deref() {
            Some(email) => format!("Mounted Google Drive ({email}) at {}", remote.url),
            None => format!("Mounted Google Drive at {}", remote.url),
        });

    Ok(MountGoogleDriveOauthResponse {
        remote,
        folder,
        account_email,
        authenticated_via_browser,
        message,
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
        Some("gdrive-free") => Some("gdrive-free".to_string()),
        Some("custom") => Some("custom".to_string()),
        Some("unlimited") => Some("unlimited".to_string()),
        Some(other) => {
            return Err(IpcError::invalid_input(format!(
                "Invalid quota preset \"{other}\". Expected \"r2-free\", \"gdrive-free\", \"custom\", or \"unlimited\"."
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
        Some("gdrive-free") => {
            if normalized.max_bytes.is_none() {
                normalized.max_bytes = Some(GOOGLE_DRIVE_SAFE_CAP_BYTES);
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
