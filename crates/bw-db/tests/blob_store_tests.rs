use std::time::Duration;

use bw_core::blob::{
    BlobError, BlobStore, attachment_storage_key, avatar_storage_key, thumbnail_storage_key,
};
use bw_core::types::{AttachmentId, UserId};
use bw_db::blob::LocalBlobStore;
use bytes::Bytes;
use tempfile::TempDir;

#[tokio::test]
async fn local_blob_store_roundtrip_and_overwrite() {
    let dir = TempDir::new().expect("tempdir");
    let store = LocalBlobStore::new(dir.path());
    let key = attachment_storage_key(AttachmentId(42), "ab12cd34ef567890");

    assert!(!store.exists(&key).await.expect("exists false"));
    assert!(store.get(&key).await.expect("get none").is_none());

    store
        .put(&key, Bytes::from_static(b"hello-boardwright"))
        .await
        .expect("put initial");
    assert!(store.exists(&key).await.expect("exists true"));
    assert_eq!(
        store.get(&key).await.expect("get some"),
        Some(Bytes::from_static(b"hello-boardwright"))
    );

    // Overwrite atomically
    store
        .put(&key, Bytes::from_static(b"updated-payload"))
        .await
        .expect("put overwrite");
    assert_eq!(
        store.get(&key).await.expect("get updated"),
        Some(Bytes::from_static(b"updated-payload"))
    );

    // presign_get returns None on disk
    assert!(
        store
            .presign_get(&key, Duration::from_secs(60), None)
            .await
            .expect("presign")
            .is_none()
    );

    // Delete & idempotent re-delete
    store.delete(&key).await.expect("delete");
    assert!(!store.exists(&key).await.expect("exists after delete"));
    store.delete(&key).await.expect("idempotent delete");
}

#[tokio::test]
async fn local_blob_store_rejects_traversal_and_malformed_keys() {
    let dir = TempDir::new().expect("tempdir");
    let store = LocalBlobStore::new(dir.path());

    for bad in [
        "",
        "../secret.txt",
        "attachments/../escape.bin",
        "/etc/passwd",
        r"attachments\win\path",
        "attachments/null\0byte",
    ] {
        assert!(matches!(
            store.put(bad, Bytes::from_static(b"x")).await,
            Err(BlobError::InvalidKey(_))
        ));
        assert!(matches!(
            store.get(bad).await,
            Err(BlobError::InvalidKey(_))
        ));
        assert!(matches!(
            store.delete(bad).await,
            Err(BlobError::InvalidKey(_))
        ));
        assert!(matches!(
            store.exists(bad).await,
            Err(BlobError::InvalidKey(_))
        ));
    }
}

#[test]
fn storage_key_helpers_produce_sharded_paths() {
    assert_eq!(
        attachment_storage_key(AttachmentId(7), "DEADBEEF001122334455"),
        "attachments/de/ad/7_deadbeef00112233"
    );
    assert_eq!(
        thumbnail_storage_key(AttachmentId(7), "DEADBEEF001122334455"),
        "thumbnails/de/ad/7_deadbeef00112233.webp"
    );
    assert_eq!(
        avatar_storage_key(UserId(99), "0123456789abcdef"),
        "avatars/01/23/u99_0123456789abcdef.webp"
    );
}
