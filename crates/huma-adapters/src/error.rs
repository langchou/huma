use huma_core::error::CoreError;
use huma_core::ids::HarnessId;
use thiserror::Error;

/// Canonical error type for `huma-adapters` discovery, export, and multi-head restore operations.
#[derive(Debug, Error)]
pub enum AdapterError {
    #[error("core error: {0}")]
    Core(#[from] CoreError),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("parse error ({harness}): {message}")]
    Parse { harness: HarnessId, message: String },

    #[error("conversation not found ({harness}): {conversation_id}")]
    ConversationNotFound {
        harness: HarnessId,
        conversation_id: String,
    },

    #[error("harness not detected or data directory unavailable ({harness}): {reason}")]
    NotDetected { harness: HarnessId, reason: String },

    #[error("blocked by macOS TCC path guard: {path}")]
    TccProtectedPath { path: String },

    #[error("restore failed ({harness}): {message}")]
    RestoreFailed { harness: HarnessId, message: String },

    #[error("unsupported operation ({harness}): {message}")]
    Unsupported { harness: HarnessId, message: String },

    #[error("{0}")]
    Other(String),
}

impl AdapterError {
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::Core(_) => "ADAPTER_CORE",
            Self::Io(_) => "ADAPTER_IO",
            Self::Sqlite(_) => "ADAPTER_SQLITE",
            Self::Parse { .. } => "ADAPTER_PARSE",
            Self::ConversationNotFound { .. } => "ADAPTER_CONVERSATION_NOT_FOUND",
            Self::NotDetected { .. } => "ADAPTER_NOT_DETECTED",
            Self::TccProtectedPath { .. } => "ADAPTER_TCC_PROTECTED",
            Self::RestoreFailed { .. } => "ADAPTER_RESTORE_FAILED",
            Self::Unsupported { .. } => "ADAPTER_UNSUPPORTED",
            Self::Other(_) => "ADAPTER_OTHER",
        }
    }
}

impl From<serde_json::Error> for AdapterError {
    fn from(err: serde_json::Error) -> Self {
        Self::Other(format!("json error: {err}"))
    }
}

pub type AdapterResult<T> = Result<T, AdapterError>;
