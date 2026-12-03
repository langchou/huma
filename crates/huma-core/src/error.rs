use thiserror::Error;

/// Canonical error type for `huma-core` operations.
///
/// Each variant maps to a stable diagnostic `error_code()` suitable for Tauri IPC
/// and structured enterprise audit logging.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("invalid {kind} identifier '{value}': {reason}")]
    InvalidIdentifier {
        kind: &'static str,
        value: String,
        reason: String,
    },

    #[error("invalid HLC encoding: {0}")]
    InvalidHlc(String),

    #[error("clock skew exceeded: remote={remote_ms}ms, local={local_ms}ms, max_drift={max_drift_ms}ms")]
    ClockSkew {
        remote_ms: u64,
        local_ms: u64,
        max_drift_ms: u64,
    },

    #[error("invalid content hash: {0}")]
    InvalidHash(String),

    #[error("unknown harness id: '{0}'")]
    InvalidHarness(String),

    #[error("serialization error: {0}")]
    Serialization(String),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    #[error("database error: {0}")]
    Database(String),

    #[error("cryptography error: {0}")]
    Crypto(String),

    #[error("blocked by DLP policy (rule={rule_id}): {message}")]
    DlpBlocked { rule_id: String, message: String },

    #[error("CAS integrity mismatch: expected {expected}, actual {actual}")]
    CasCorrupt { expected: String, actual: String },

    #[error("missing {kind} object: {hash}")]
    MissingObject { kind: &'static str, hash: String },

    #[error("{entity} not found: {id}")]
    NotFound { entity: &'static str, id: String },

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("migration error: {0}")]
    Migration(String),

    #[error("not implemented yet: {0}")]
    NotImplemented(&'static str),

    #[error("{0}")]
    Other(String),
}

impl CoreError {
    /// Returns a stable, machine-readable error code for IPC / UI i18n mapping.
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidIdentifier { .. } => "CORE_INVALID_IDENTIFIER",
            Self::InvalidHlc(_) => "CORE_INVALID_HLC",
            Self::ClockSkew { .. } => "CORE_CLOCK_SKEW",
            Self::InvalidHash(_) => "CORE_INVALID_HASH",
            Self::InvalidHarness(_) => "CORE_INVALID_HARNESS",
            Self::Serialization(_) => "CORE_SERIALIZATION",
            Self::Io(_) => "CORE_IO",
            Self::Database(_) => "CORE_DATABASE",
            Self::Crypto(_) => "CORE_CRYPTO",
            Self::DlpBlocked { .. } => "CORE_DLP_BLOCKED",
            Self::CasCorrupt { .. } => "CORE_CAS_CORRUPT",
            Self::MissingObject { .. } => "CORE_MISSING_OBJECT",
            Self::NotFound { .. } => "CORE_NOT_FOUND",
            Self::Conflict(_) => "CORE_CONFLICT",
            Self::Migration(_) => "CORE_MIGRATION",
            Self::NotImplemented(_) => "CORE_NOT_IMPLEMENTED",
            Self::Other(_) => "CORE_OTHER",
        }
    }
}

impl From<serde_json::Error> for CoreError {
    fn from(err: serde_json::Error) -> Self {
        Self::Serialization(err.to_string())
    }
}

impl From<serde_yaml::Error> for CoreError {
    fn from(err: serde_yaml::Error) -> Self {
        Self::Serialization(err.to_string())
    }
}

impl From<rusqlite::Error> for CoreError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Database(err.to_string())
    }
}

pub type CoreResult<T> = Result<T, CoreError>;
