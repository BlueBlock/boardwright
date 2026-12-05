//! Error types and clean HTTP responses for `bw-web`.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bw_db::error::DbError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid TOML configuration: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("configuration validation failed: {0}")]
    Validation(String),
}

#[derive(Debug, Error)]
pub enum ThemeError {
    #[error("theme I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid theme manifest: {0}")]
    Manifest(#[from] toml::de::Error),
    #[error("invalid theme structure: {0}")]
    Validation(String),
    #[error("template error: {0}")]
    Template(#[from] minijinja::Error),
}

#[derive(Debug, Error)]
pub enum WebError {
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("too many requests")]
    TooManyRequests { retry_after: u64, message: String },
    #[error("service unavailable")]
    ServiceUnavailable { retry_after: u64, message: String },
    #[error("internal server error: {0}")]
    Internal(String),
    #[error("database error: {0}")]
    Database(#[from] DbError),
    #[error("theme error: {0}")]
    Theme(#[from] ThemeError),
}

impl IntoResponse for WebError {
    fn into_response(self) -> Response {
        match &self {
            WebError::BadRequest(m) => (StatusCode::BAD_REQUEST, m.clone()).into_response(),
            WebError::Unauthorized(m) => (StatusCode::UNAUTHORIZED, m.clone()).into_response(),
            WebError::Forbidden(m) => (StatusCode::FORBIDDEN, m.clone()).into_response(),
            WebError::NotFound(m) => (StatusCode::NOT_FOUND, m.clone()).into_response(),
            WebError::TooManyRequests {
                retry_after,
                message,
            } => {
                let mut res = (StatusCode::TOO_MANY_REQUESTS, message.clone()).into_response();
                if let Ok(hv) = HeaderValue::from_str(&retry_after.to_string()) {
                    res.headers_mut().insert(header::RETRY_AFTER, hv);
                }
                res
            }
            WebError::ServiceUnavailable {
                retry_after,
                message,
            } => {
                let mut res = (StatusCode::SERVICE_UNAVAILABLE, message.clone()).into_response();
                if let Ok(hv) = HeaderValue::from_str(&retry_after.to_string()) {
                    res.headers_mut().insert(header::RETRY_AFTER, hv);
                }
                res
            }
            WebError::Internal(m) => {
                tracing::error!(error = %m, "internal web error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal Server Error".to_string(),
                )
                    .into_response()
            }
            WebError::Database(DbError::InvalidInput(m)) => {
                (StatusCode::BAD_REQUEST, m.clone()).into_response()
            }
            WebError::Database(DbError::NotFound(m)) => {
                (StatusCode::NOT_FOUND, m.clone()).into_response()
            }
            WebError::Database(DbError::Conflict(m)) => {
                (StatusCode::CONFLICT, m.clone()).into_response()
            }
            WebError::Database(e) => {
                tracing::error!(error = %e, "database error during HTTP request");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal Server Error".to_string(),
                )
                    .into_response()
            }
            WebError::Theme(e) => {
                tracing::error!(error = %e, "theme render error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Template Render Error".to_string(),
                )
                    .into_response()
            }
        }
    }
}
