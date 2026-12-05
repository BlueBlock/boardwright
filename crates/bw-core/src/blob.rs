//! Storage abstraction (`BlobStore`) and sharded object key builders.

use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use thiserror::Error;

use crate::types::{AttachmentId, UserId};

#[derive(Debug, Error)]
pub enum BlobError {
    #[error("invalid storage key: {0}")]
    InvalidKey(String),
    #[error("blob I/O error: {0}")]
    Io(String),
}

#[async_trait]
pub trait BlobStore: Send + Sync {
    async fn put(&self, key: &str, data: Bytes) -> Result<(), BlobError>;
    async fn get(&self, key: &str) -> Result<Option<Bytes>, BlobError>;
    async fn delete(&self, key: &str) -> Result<(), BlobError>;
    async fn exists(&self, key: &str) -> Result<bool, BlobError>;
    /// Optional short-lived presigned URL for CDN/S3/R2 offloading (Phase 4).
    /// Returns `Ok(None)` for local disk storage.
    async fn presign_get(
        &self,
        key: &str,
        ttl: Duration,
        content_disposition: Option<&str>,
    ) -> Result<Option<String>, BlobError>;
}

/// Validates that a storage key is normalized and free of path traversal segments.
pub fn validate_storage_key(key: &str) -> Result<(), BlobError> {
    if key.is_empty()
        || key.starts_with('/')
        || key.contains('\\')
        || key.contains("..")
        || key.contains('\0')
    {
        return Err(BlobError::InvalidKey(key.to_string()));
    }
    Ok(())
}

#[must_use]
pub fn attachment_storage_key(id: AttachmentId, sha256_hex: &str) -> String {
    let prefix = normalized_hex_prefix(sha256_hex);
    format!(
        "attachments/{}/{}/{}_{}",
        &prefix[0..2],
        &prefix[2..4],
        id.0,
        &prefix[0..16]
    )
}

#[must_use]
pub fn thumbnail_storage_key(id: AttachmentId, sha256_hex: &str) -> String {
    let prefix = normalized_hex_prefix(sha256_hex);
    format!(
        "thumbnails/{}/{}/{}_{}.webp",
        &prefix[0..2],
        &prefix[2..4],
        id.0,
        &prefix[0..16]
    )
}

#[must_use]
pub fn avatar_storage_key(user_id: UserId, sha256_hex: &str) -> String {
    let prefix = normalized_hex_prefix(sha256_hex);
    format!(
        "avatars/{}/{}/u{}_{}.webp",
        &prefix[0..2],
        &prefix[2..4],
        user_id.0,
        &prefix[0..16]
    )
}

fn normalized_hex_prefix(sha256_hex: &str) -> String {
    let mut clean: String = sha256_hex
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(16)
        .collect::<String>()
        .to_ascii_lowercase();
    while clean.len() < 16 {
        clean.push('0');
    }
    clean
}
