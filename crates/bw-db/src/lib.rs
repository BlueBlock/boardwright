//! PostgreSQL repositories, migrations, and storage implementations for Boardwright.

pub mod admin;
pub mod auth;
pub mod beyond;
pub mod blob;
pub mod error;
pub mod federation;
pub mod forum;
pub mod jobs;
pub mod media;
pub mod moderation;
pub mod plugins;
pub mod pm;
pub mod polls;
pub mod pool;
pub mod presence;
pub mod profile;
pub mod rbac;
pub mod read_state;
pub mod s3_blob;
pub mod seed;
pub mod seed_cars;
pub mod settings;
pub mod social;
pub mod tags;
pub mod users;
pub mod v14;
pub mod v15;
pub mod v156;
pub mod v159_admin;
pub mod v159_oidc;
pub mod v159_pages;
pub mod wave2;
pub mod webhooks;

pub use pool::MIGRATOR;

pub const CRATE_NAME: &str = "bw-db";
