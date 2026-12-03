use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Unified server error type mapped cleanly to HTTP status codes and JSON error envelopes.
#[derive(Debug, Error)]
pub enum ServerError {
    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("bad request: {0}")]
    BadRequest(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("kms access denied: {0}")]
    KmsDenied(String),

    #[error("database error: {0}")]
    Database(String),

    #[error("crypto error: {0}")]
    Crypto(String),

    #[error("configuration error: {0}")]
    Config(String),

    #[error("internal server error: {0}")]
    Internal(String),
}

pub type ServerResult<T> = Result<T, ServerError>;

impl ServerError {
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) | Self::KmsDenied(_) => StatusCode::FORBIDDEN,
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Database(_) | Self::Crypto(_) | Self::Config(_) | Self::Internal(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    }

    pub fn error_code(&self) -> &'static str {
        match self {
            Self::Unauthorized(_) => "SERVER_UNAUTHORIZED",
            Self::Forbidden(_) => "SERVER_FORBIDDEN",
            Self::BadRequest(_) => "SERVER_BAD_REQUEST",
            Self::NotFound(_) => "SERVER_NOT_FOUND",
            Self::Conflict(_) => "SERVER_CONFLICT",
            Self::KmsDenied(_) => "SERVER_KMS_DENIED",
            Self::Database(_) => "SERVER_DATABASE",
            Self::Crypto(_) => "SERVER_CRYPTO",
            Self::Config(_) => "SERVER_CONFIG",
            Self::Internal(_) => "SERVER_INTERNAL",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorEnvelope {
    pub error: ErrorBody,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
}

impl IntoResponse for ServerError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        let body = ErrorEnvelope {
            error: ErrorBody {
                code: self.error_code().to_string(),
                message: self.to_string(),
            },
        };
        (status, Json(body)).into_response()
    }
}

impl From<huma_core::CoreError> for ServerError {
    fn from(err: huma_core::CoreError) -> Self {
        match err {
            huma_core::CoreError::InvalidIdentifier { .. }
            | huma_core::CoreError::InvalidHash(_) => Self::BadRequest(err.to_string()),
            huma_core::CoreError::NotFound { .. } => Self::NotFound(err.to_string()),
            huma_core::CoreError::Conflict(msg) => Self::Conflict(msg),
            huma_core::CoreError::Crypto(msg) => Self::Crypto(msg),
            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for ServerError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Database(err.to_string())
    }
}

impl From<serde_json::Error> for ServerError {
    fn from(err: serde_json::Error) -> Self {
        Self::BadRequest(format!("JSON error: {err}"))
    }
}
