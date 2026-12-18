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
    /// Returns the total byte length of the stored object without reading its body when supported.
    async fn size(&self, key: &str) -> Result<Option<u64>, BlobError> {
        Ok(self.get(key).await?.map(|b| b.len() as u64))
    }
    /// Reads an inclusive byte range `[start, end_inclusive]` from the stored object, returning
    /// `(slice_bytes, total_object_size)`. Local disk stores seek directly without buffering the
    /// full file into memory.
    async fn get_range(
        &self,
        key: &str,
        start: u64,
        end_inclusive: u64,
    ) -> Result<Option<(Bytes, u64)>, BlobError> {
        let Some(all) = self.get(key).await? else {
            return Ok(None);
        };
        let total = all.len() as u64;
        if total == 0 || start >= total || end_inclusive < start {
            return Ok(Some((Bytes::new(), total)));
        }
        let clamped_end = end_inclusive.min(total - 1);
        let s = usize::try_from(start).unwrap_or(0);
        let e = usize::try_from(clamped_end).unwrap_or(all.len().saturating_sub(1));
        Ok(Some((all.slice(s..=e), total)))
    }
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

#[must_use]
pub fn embed_thumbnail_storage_key(url_hash_hex: &str, ext: &str) -> String {
    let prefix = normalized_hex_prefix(url_hash_hex);
    let clean_ext = match ext.to_ascii_lowercase().as_str() {
        "png" => "png",
        "webp" => "webp",
        _ => "jpg",
    };
    format!(
        "embed_thumbs/{}/{}/{}.{}",
        &prefix[0..2],
        &prefix[2..4],
        url_hash_hex
            .chars()
            .filter(char::is_ascii_hexdigit)
            .take(64)
            .collect::<String>()
            .to_ascii_lowercase(),
        clean_ext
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
