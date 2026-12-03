use crate::error::{ServerError, ServerResult};
use crate::presign::S3PresignConfig;
use huma_core::ids::OrgId;
use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;

/// Database backend selected from `HUMA_SERVER_DATABASE_URL`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatabaseConfig {
    /// Embedded SQLite WAL database (`sqlite://path/to/db` or `sqlite://:memory:`).
    Sqlite {
        /// `None` denotes an in-memory database (`sqlite://:memory:`).
        path: Option<PathBuf>,
        /// Number of read-only WAL connections for concurrent reads (file-backed mode).
        reader_pool_size: usize,
        /// Maximum number of queued writes coalesced into a single `IMMEDIATE` transaction.
        max_write_batch: usize,
    },
    /// Production high-concurrency PostgreSQL database (`postgres://...` / `postgresql://...`).
    Postgres {
        url: String,
        max_pool_size: usize,
    },
}

impl DatabaseConfig {
    pub fn parse_url(raw: &str) -> ServerResult<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ServerError::Config(
                "HUMA_SERVER_DATABASE_URL cannot be empty".to_string(),
            ));
        }

        if let Some(rest) = trimmed.strip_prefix("sqlite://") {
            let path_part = rest.trim();
            if path_part.is_empty() || path_part == ":memory:" {
                return Ok(Self::Sqlite {
                    path: None,
                    reader_pool_size: 4,
                    max_write_batch: 128,
                });
            }
            return Ok(Self::Sqlite {
                path: Some(PathBuf::from(path_part)),
                reader_pool_size: 8,
                max_write_batch: 128,
            });
        }

        if trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://") {
            return Ok(Self::Postgres {
                url: trimmed.to_string(),
                max_pool_size: 32,
            });
        }

        Err(ServerError::Config(format!(
            "unsupported HUMA_SERVER_DATABASE_URL scheme '{trimmed}': expected sqlite:// or postgres://"
        )))
    }
}

/// Complete configuration for running `huma-server`.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind: SocketAddr,
    pub database: DatabaseConfig,
    pub s3: S3PresignConfig,
    pub default_org_id: OrgId,
    /// Optional bootstrap admin bearer token seeded at startup (`HUMA_SERVER_ADMIN_TOKEN`).
    pub admin_token: Option<String>,
    /// SSE broadcast channel capacity.
    pub sse_capacity: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:8787".parse().expect("valid default socket addr"),
            database: DatabaseConfig::Sqlite {
                path: Some(PathBuf::from("huma-server.db")),
                reader_pool_size: 8,
                max_write_batch: 128,
            },
            s3: S3PresignConfig::default(),
            default_org_id: OrgId::new("default").expect("valid default org"),
            admin_token: None,
            sse_capacity: 4096,
        }
    }
}

impl ServerConfig {
    /// Loads configuration from `HUMA_SERVER_*` environment variables with optional CLI overrides.
    pub fn from_env_and_args<I, S>(args: I) -> ServerResult<Self>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut bind_str =
            env::var("HUMA_SERVER_BIND").unwrap_or_else(|_| "127.0.0.1:8787".to_string());
        let mut db_url = env::var("HUMA_SERVER_DATABASE_URL")
            .unwrap_or_else(|_| "sqlite://./huma-server.db".to_string());
        let mut admin_token = env::var("HUMA_SERVER_ADMIN_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let mut default_org_str =
            env::var("HUMA_SERVER_DEFAULT_ORG").unwrap_or_else(|_| "default".to_string());

        let mut s3 = S3PresignConfig::from_env()?;

        let mut iter = args.into_iter().map(Into::into).peekable();
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--bind" => {
                    bind_str = iter.next().ok_or_else(|| {
                        ServerError::Config("--bind requires a host:port value".to_string())
                    })?;
                }
                "--database-url" => {
                    db_url = iter.next().ok_or_else(|| {
                        ServerError::Config("--database-url requires a URL value".to_string())
                    })?;
                }
                "--admin-token" => {
                    let val = iter.next().ok_or_else(|| {
                        ServerError::Config("--admin-token requires a token value".to_string())
                    })?;
                    admin_token = Some(val);
                }
                "--default-org" => {
                    default_org_str = iter.next().ok_or_else(|| {
                        ServerError::Config("--default-org requires an org ID".to_string())
                    })?;
                }
                "--s3-bucket" => {
                    s3.bucket = iter.next().ok_or_else(|| {
                        ServerError::Config("--s3-bucket requires a bucket name".to_string())
                    })?;
                }
                "--s3-endpoint" => {
                    s3.endpoint = Some(iter.next().ok_or_else(|| {
                        ServerError::Config("--s3-endpoint requires a URL".to_string())
                    })?);
                }
                "--s3-region" => {
                    s3.region = iter.next().ok_or_else(|| {
                        ServerError::Config("--s3-region requires a region".to_string())
                    })?;
                }
                other if other.starts_with('-') => {
                    return Err(ServerError::Config(format!("unknown CLI flag: '{other}'")));
                }
                _ => {}
            }
        }

        let bind: SocketAddr = bind_str.parse().map_err(|e| {
            ServerError::Config(format!("invalid HUMA_SERVER_BIND '{bind_str}': {e}"))
        })?;
        let database = DatabaseConfig::parse_url(&db_url)?;
        let default_org_id = OrgId::new(default_org_str)?;

        Ok(Self {
            bind,
            database,
            s3,
            default_org_id,
            admin_token,
            sse_capacity: 4096,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sqlite_and_postgres_database_urls() {
        assert_eq!(
            DatabaseConfig::parse_url("sqlite://:memory:").unwrap(),
            DatabaseConfig::Sqlite {
                path: None,
                reader_pool_size: 4,
                max_write_batch: 128,
            }
        );

        assert_eq!(
            DatabaseConfig::parse_url("sqlite:///var/lib/huma/catalog.db").unwrap(),
            DatabaseConfig::Sqlite {
                path: Some(PathBuf::from("/var/lib/huma/catalog.db")),
                reader_pool_size: 8,
                max_write_batch: 128,
            }
        );

        assert!(matches!(
            DatabaseConfig::parse_url("postgres://huma:pass@127.0.0.1:5432/huma_v2").unwrap(),
            DatabaseConfig::Postgres { .. }
        ));

        assert!(DatabaseConfig::parse_url("mysql://localhost/db").is_err());
    }
}
