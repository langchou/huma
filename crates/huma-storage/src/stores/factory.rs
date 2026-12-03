//! Unified [`ObjectStore`] factory routing all Huma v2 remote schemes to their pure-Rust
//! storage backends.

use crate::stores::{
    GoogleDriveConfig, GoogleDriveObjectStore, LocalObjectStore, RcloneConfig, RcloneObjectStore,
    S3Config, S3ObjectStore, WebdavConfig, WebdavObjectStore,
};
use crate::url::{
    parse_remote_url, ParsedRemoteUrl, RemoteConfig, RemoteCredentials, S3Provider,
};
use crate::{ObjectStore, StorageError, StorageResult};
use std::sync::Arc;

/// Instantiates the appropriate pure-Rust [`ObjectStore`] for `config` and `credentials`.
pub fn create_object_store(
    config: &RemoteConfig,
    credentials: &RemoteCredentials,
) -> StorageResult<Arc<dyn ObjectStore>> {
    let parsed = parse_remote_url(&config.url)?;

    match parsed {
        ParsedRemoteUrl::S3 {
            provider,
            bucket,
            prefix,
            endpoint: url_endpoint,
            region: url_region,
            account_id: url_account_id,
            path_style: url_path_style,
            ..
        } => {
            let s3_creds = match credentials {
                RemoteCredentials::S3(c) => c,
                _ => {
                    return Err(StorageError::InvalidConfig(format!(
                        "remote '{}' ({}) requires S3 credentials",
                        config.name,
                        provider.remote_kind()
                    )));
                }
            };

            let account_id = s3_creds
                .account_id
                .clone()
                .or_else(|| config.account_id.clone())
                .or(url_account_id);

            let region = s3_creds
                .region
                .clone()
                .or_else(|| config.region.clone())
                .or(url_region)
                .unwrap_or_else(|| match provider {
                    S3Provider::CloudflareR2 => "auto".to_string(),
                    S3Provider::AliyunOss => "cn-hangzhou".to_string(),
                    S3Provider::AwsS3 => "us-east-1".to_string(),
                });

            let endpoint = s3_creds
                .endpoint
                .clone()
                .or_else(|| config.endpoint.clone())
                .or(url_endpoint)
                .or_else(|| match provider {
                    S3Provider::CloudflareR2 => account_id
                        .as_deref()
                        .map(|id| format!("https://{id}.r2.cloudflarestorage.com")),
                    S3Provider::AliyunOss => Some(format!("https://oss-{region}.aliyuncs.com")),
                    S3Provider::AwsS3 => None,
                });

            let default_path_style = match provider {
                S3Provider::CloudflareR2 => true,
                S3Provider::AliyunOss => false,
                S3Provider::AwsS3 => endpoint.is_some(),
            };
            let path_style = config
                .path_style
                .or(url_path_style)
                .unwrap_or(default_path_style);

            let mut s3_cfg = S3Config::new(
                provider.remote_kind(),
                bucket,
                region,
                s3_creds.access_key_id.clone(),
                s3_creds.secret_access_key.clone(),
            );
            s3_cfg.prefix = prefix;
            s3_cfg.endpoint = endpoint;
            s3_cfg.path_style = path_style;
            s3_cfg.session_token = s3_creds.session_token.clone();

            Ok(Arc::new(S3ObjectStore::new(s3_cfg)?))
        }

        ParsedRemoteUrl::WebDav {
            http_base_url,
            username: url_user,
            password: url_pass,
            ..
        } => {
            let dav_creds = match credentials {
                RemoteCredentials::WebDav(c) => Some(c),
                RemoteCredentials::None => None,
                _ => {
                    return Err(StorageError::InvalidConfig(format!(
                        "remote '{}' (webdav) received incompatible credentials",
                        config.name
                    )));
                }
            };

            let mut dav_cfg = WebdavConfig::new(http_base_url);
            dav_cfg.username = dav_creds.and_then(|c| c.username.clone()).or(url_user);
            dav_cfg.password = dav_creds.and_then(|c| c.password.clone()).or(url_pass);
            dav_cfg.bearer_token = dav_creds.and_then(|c| c.bearer_token.clone());

            Ok(Arc::new(WebdavObjectStore::new(dav_cfg)?))
        }

        ParsedRemoteUrl::GDrive {
            space,
            folder_path,
            root_folder_id,
            ..
        } => {
            let gd_creds = match credentials {
                RemoteCredentials::GDrive(c) => c,
                _ => {
                    return Err(StorageError::InvalidConfig(format!(
                        "remote '{}' (gdrive) requires Google Drive OAuth credentials",
                        config.name
                    )));
                }
            };

            let mut gd_cfg = GoogleDriveConfig {
                space,
                folder_path,
                root_folder_id,
                client_id: gd_creds.client_id.clone(),
                client_secret: gd_creds.client_secret.clone(),
                refresh_token: gd_creds.refresh_token.clone(),
                access_token: gd_creds.access_token.clone(),
                access_token_expires_at: gd_creds.access_token_expires_at.clone(),
                account_email: gd_creds.account_email.clone(),
                ..GoogleDriveConfig::default()
            };
            if let Some(ref api) = gd_creds.api_base_url {
                gd_cfg.api_base_url = api.clone();
            }
            if let Some(ref upload) = gd_creds.upload_base_url {
                gd_cfg.upload_base_url = upload.clone();
            }
            if let Some(ref tok) = gd_creds.token_url {
                gd_cfg.token_url = tok.clone();
            }

            Ok(Arc::new(GoogleDriveObjectStore::new(gd_cfg)?))
        }

        ParsedRemoteUrl::Local { local_path, .. } => Ok(Arc::new(LocalObjectStore::new(local_path))),

        ParsedRemoteUrl::Rclone {
            remote_name,
            remote_path,
            ..
        } => Ok(Arc::new(RcloneObjectStore::new(RcloneConfig {
            remote_name,
            remote_path,
            rclone_bin: config.rclone_bin.clone(),
        })?)),

        ParsedRemoteUrl::HumaServer { sanitized_url, .. } => Err(StorageError::Unsupported(
            format!(
                "remote '{}' ({sanitized_url}) uses Mode B huma-server SyncCatalog (Phase 4) rather than a raw ObjectStore",
                config.name
            ),
        )),
    }
}
