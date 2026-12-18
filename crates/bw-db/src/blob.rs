//! Atomic local-filesystem implementation of `bw_core::blob::BlobStore`.

use std::io::SeekFrom;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use bw_core::blob::{BlobError, BlobStore, validate_storage_key};
use bytes::Bytes;
use rand::RngCore;
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

#[derive(Debug, Clone)]
pub struct LocalBlobStore {
    root: PathBuf,
}

impl LocalBlobStore {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn resolve_path(&self, key: &str) -> Result<PathBuf, BlobError> {
        validate_storage_key(key)?;
        let rel = Path::new(key);
        let mut out = self.root.clone();
        let mut component_count = 0usize;
        for comp in rel.components() {
            match comp {
                Component::Normal(seg) => {
                    if seg.is_empty() {
                        return Err(BlobError::InvalidKey(key.to_string()));
                    }
                    out.push(seg);
                    component_count += 1;
                }
                _ => return Err(BlobError::InvalidKey(key.to_string())),
            }
        }
        if component_count == 0 {
            return Err(BlobError::InvalidKey(key.to_string()));
        }
        Ok(out)
    }
}

#[async_trait]
impl BlobStore for LocalBlobStore {
    async fn put(&self, key: &str, data: Bytes) -> Result<(), BlobError> {
        let target = self.resolve_path(key)?;
        let parent = target
            .parent()
            .ok_or_else(|| BlobError::InvalidKey(key.to_string()))?;
        fs::create_dir_all(parent)
            .await
            .map_err(|e| BlobError::Io(e.to_string()))?;

        let mut suffix_bytes = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut suffix_bytes);
        let tmp_name = format!(
            ".tmp-{}-{}",
            target
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("blob"),
            hex::encode(suffix_bytes)
        );
        let tmp_path = parent.join(tmp_name);

        let write_result = async {
            let mut file = fs::File::create(&tmp_path).await?;
            file.write_all(&data).await?;
            file.sync_all().await?;
            drop(file);
            fs::rename(&tmp_path, &target).await?;
            Ok::<(), std::io::Error>(())
        }
        .await;

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path).await;
            return Err(BlobError::Io(err.to_string()));
        }
        Ok(())
    }

    async fn get(&self, key: &str) -> Result<Option<Bytes>, BlobError> {
        let target = self.resolve_path(key)?;
        match fs::read(&target).await {
            Ok(buf) => Ok(Some(Bytes::from(buf))),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(BlobError::Io(err.to_string())),
        }
    }

    async fn delete(&self, key: &str) -> Result<(), BlobError> {
        let target = self.resolve_path(key)?;
        match fs::remove_file(&target).await {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(BlobError::Io(err.to_string())),
        }
    }

    async fn exists(&self, key: &str) -> Result<bool, BlobError> {
        let target = self.resolve_path(key)?;
        fs::try_exists(&target)
            .await
            .map_err(|e| BlobError::Io(e.to_string()))
    }

    async fn size(&self, key: &str) -> Result<Option<u64>, BlobError> {
        let target = self.resolve_path(key)?;
        match fs::metadata(&target).await {
            Ok(meta) => Ok(Some(meta.len())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(BlobError::Io(err.to_string())),
        }
    }

    async fn get_range(
        &self,
        key: &str,
        start: u64,
        end_inclusive: u64,
    ) -> Result<Option<(Bytes, u64)>, BlobError> {
        let target = self.resolve_path(key)?;
        let mut file = match fs::File::open(&target).await {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(BlobError::Io(err.to_string())),
        };
        let total = file
            .metadata()
            .await
            .map_err(|e| BlobError::Io(e.to_string()))?
            .len();
        if total == 0 || start >= total || end_inclusive < start {
            return Ok(Some((Bytes::new(), total)));
        }
        let clamped_end = end_inclusive.min(total - 1);
        let to_read = (clamped_end - start) + 1;
        file.seek(SeekFrom::Start(start))
            .await
            .map_err(|e| BlobError::Io(e.to_string()))?;
        let cap = usize::try_from(to_read).unwrap_or(0).min(16 * 1024 * 1024);
        let mut buf = Vec::with_capacity(cap);
        file.take(to_read)
            .read_to_end(&mut buf)
            .await
            .map_err(|e| BlobError::Io(e.to_string()))?;
        Ok(Some((Bytes::from(buf), total)))
    }

    async fn presign_get(
        &self,
        key: &str,
        _ttl: Duration,
        _content_disposition: Option<&str>,
    ) -> Result<Option<String>, BlobError> {
        validate_storage_key(key)?;
        Ok(None)
    }
}
