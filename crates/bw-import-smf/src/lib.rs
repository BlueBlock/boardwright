//! Clean-room SMF 2.0 / 2.1 read-only auditor and migration adapter for `bw-import`.

pub mod audit;
pub mod pm;
pub mod reader;
pub mod schema;
pub mod tables;
pub mod util;

use bw_import::ImportError;
use thiserror::Error;

pub const CRATE_NAME: &str = "bw-import-smf";

#[derive(Debug, Error)]
pub enum SmfError {
    #[error("invalid CLI arguments or configuration: {0}")]
    InvalidArgs(String),

    #[error("SMF source blocked readiness check: {0}")]
    Blocked(String),

    #[error("MySQL connection/query error: {0}")]
    Mysql(#[from] sqlx::Error),

    #[error("import engine error: {0}")]
    Import(#[from] ImportError),

    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
}
