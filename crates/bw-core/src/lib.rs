//! Pure domain models, RBAC evaluator, cutoff-safe read-state engine,
//! password hashing/upgrade service, SSRF guards, BlobStore traits, and plugin traits.

pub mod blob;
pub mod crypto;
pub mod diff;
pub mod features;
pub mod ip_allowlist;
pub mod media;
pub mod password;
pub mod plugin;
pub mod rbac;
pub mod read_state;
pub mod search;
pub mod ssrf;
pub mod totp;
pub mod types;
pub mod ux;
pub mod webauthn;

pub const CRATE_NAME: &str = "bw-core";
