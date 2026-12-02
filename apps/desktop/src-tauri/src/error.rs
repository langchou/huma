use serde::Serialize;
use std::fmt;

/// Standardized IPC error returned by all Tauri commands to the frontend.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl IpcError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            detail: None,
        }
    }

    pub fn with_detail(
        code: impl Into<String>,
        message: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        let d = detail.into();
        Self {
            code: code.into(),
            message: message.into(),
            detail: if d.trim().is_empty() { None } else { Some(d) },
        }
    }

    pub fn not_initialized(huma_home: &str) -> Self {
        Self::new(
            "NOT_INITIALIZED",
            format!("Huma is not initialized at \"{huma_home}\". Initialize Huma first."),
        )
    }

    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::new("INVALID_INPUT", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("NOT_FOUND", message)
    }

    pub fn io(context: impl Into<String>, err: impl fmt::Display) -> Self {
        Self::with_detail("IO_ERROR", context, err.to_string())
    }

    pub fn cli(message: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::with_detail("CLI_ERROR", message, detail)
    }

    pub fn git(message: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::with_detail("GIT_ERROR", message, detail)
    }

    pub fn updater(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("INTERNAL_ERROR", message)
    }
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(detail) = &self.detail {
            write!(f, "[{}] {}: {}", self.code, self.message, detail)
        } else {
            write!(f, "[{}] {}", self.code, self.message)
        }
    }
}

impl std::error::Error for IpcError {}

impl From<std::io::Error> for IpcError {
    fn from(err: std::io::Error) -> Self {
        Self::with_detail("IO_ERROR", "Filesystem operation failed", err.to_string())
    }
}

impl From<serde_json::Error> for IpcError {
    fn from(err: serde_json::Error) -> Self {
        Self::with_detail("PARSE_ERROR", "JSON serialization/parsing failed", err.to_string())
    }
}

pub type IpcResult<T> = Result<T, IpcError>;
