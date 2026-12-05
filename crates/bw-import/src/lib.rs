//! Source-agnostic Boardwright forum import engine.

pub mod collisions;
pub mod ir;
pub mod loader;
pub mod verify;

use bw_core::blob::BlobError;
use bw_db::error::DbError;
use thiserror::Error;

pub const CRATE_NAME: &str = "bw-import";

#[derive(Debug, Error)]
pub enum ImportError {
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),

    #[error("db repository error: {0}")]
    Db(#[from] DbError),

    #[error("blob store error: {0}")]
    Blob(#[from] BlobError),

    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),

    #[error("validation error: {0}")]
    Validation(String),
}
