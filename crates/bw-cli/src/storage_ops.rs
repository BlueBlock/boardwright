//! Object Storage CLI Parity (`BP-051`):
//! - Unified `BlobStore` builder (`LocalBlobStore` or `S3BlobStore`) from `boardwright.toml`
//! - `boardwright storage migrate --from local|s3 --to s3|local [--dry-run] [--verify]`
//! - `boardwright storage verify`

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use bw_core::blob::BlobStore;
use bw_db::blob::LocalBlobStore;
use bw_db::s3_blob::{S3BlobStore, S3Config};
use bw_web::config::AppConfig;
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;

#[derive(Debug, Serialize)]
pub struct StorageMigrateReport {
    pub from_backend: String,
    pub to_backend: String,
    pub dry_run: bool,
    pub total_keys: usize,
    pub copied: usize,
    pub skipped_already_present: usize,
    pub missing_in_source: usize,
    pub verified_ok: usize,
    pub checksum_mismatches: usize,
    pub errors: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct StorageVerifyReport {
    pub backend: String,
    pub total_keys: usize,
    pub present: usize,
    pub missing: usize,
    pub checksum_checked: usize,
    pub checksum_mismatches: usize,
    pub missing_keys: Vec<String>,
    pub mismatched_keys: Vec<String>,
    pub passed: bool,
}

/// Builds an `Arc<dyn BlobStore>` honoring `boardwright.toml` when provided (or falling back to
/// `LocalBlobStore` on `fallback_data_dir`).
pub fn build_blob_store(
    config_path: Option<&Path>,
    fallback_data_dir: &Path,
) -> Result<(Arc<dyn BlobStore>, String), anyhow::Error> {
    if let Some(path) = config_path {
        let cfg = AppConfig::load(Some(path))
            .map_err(|e| anyhow::anyhow!("failed to load config {}: {e}", path.display()))?;
        return build_blob_store_from_app_config(&cfg);
    }
    std::fs::create_dir_all(fallback_data_dir)?;
    Ok((
        Arc::new(LocalBlobStore::new(fallback_data_dir.to_path_buf())),
        format!("local ({})", fallback_data_dir.display()),
    ))
}

pub fn build_blob_store_from_app_config(
    cfg: &AppConfig,
) -> Result<(Arc<dyn BlobStore>, String), anyhow::Error> {
    if let Some(ref s3) = cfg.storage.s3
        && !s3.bucket.trim().is_empty()
    {
        let store = build_s3_store(cfg)?;
        Ok((store, format!("s3 ({})", s3.bucket)))
    } else {
        let dir = &cfg.storage.data_dir;
        std::fs::create_dir_all(dir)?;
        Ok((
            Arc::new(LocalBlobStore::new(dir.clone())),
            format!("local ({})", dir.display()),
        ))
    }
}

pub fn build_named_blob_store(
    backend_name: &str,
    cfg: &AppConfig,
) -> Result<Arc<dyn BlobStore>, anyhow::Error> {
    match backend_name.trim().to_ascii_lowercase().as_str() {
        "local" => {
            let dir = &cfg.storage.data_dir;
            std::fs::create_dir_all(dir)?;
            Ok(Arc::new(LocalBlobStore::new(dir.clone())))
        }
        "s3" => build_s3_store(cfg),
        other => anyhow::bail!("unsupported storage backend '{other}' (expected 'local' or 's3')"),
    }
}

fn build_s3_store(cfg: &AppConfig) -> Result<Arc<dyn BlobStore>, anyhow::Error> {
    let Some(ref s3) = cfg.storage.s3 else {
        anyhow::bail!("storage.s3 section is not configured in boardwright.toml");
    };
    let store = S3BlobStore::new(S3Config {
        bucket: s3.bucket.clone(),
        region: s3.region.clone(),
        endpoint: s3.endpoint.clone(),
        access_key_id: s3.access_key_id.clone(),
        secret_access_key: s3.secret_access_key.clone(),
        presign_ttl_seconds: s3.presign_ttl_seconds,
    })
    .map_err(|e| anyhow::anyhow!("invalid S3 storage config: {e}"))?;
    Ok(Arc::new(store))
}

/// Collects every database-referenced blob key across attachments, thumbnails, mirrored external
/// images, cached embed thumbnails, and user GDPR data exports.
pub async fn collect_referenced_keys(
    pool: &PgPool,
) -> Result<Vec<(String, Option<Vec<u8>>)>, anyhow::Error> {
    let mut out: Vec<(String, Option<Vec<u8>>)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let att_rows: Vec<(String, Vec<u8>, Option<String>)> =
        sqlx::query_as("SELECT storage_key, sha256, thumbnail_key FROM attachments ORDER BY id")
            .fetch_all(pool)
            .await?;
    for (sk, sha, tk) in att_rows {
        if !sk.is_empty() && seen.insert(sk.clone()) {
            let expected = if sha.len() == 32 { Some(sha) } else { None };
            out.push((sk, expected));
        }
        if let Some(t) = tk
            && !t.is_empty()
            && seen.insert(t.clone())
        {
            out.push((t, None));
        }
    }

    let ext_keys: Vec<String> = sqlx::query_scalar(
        "SELECT blob_key FROM external_image_cache WHERE blob_key IS NOT NULL AND blob_key <> ''",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    for k in ext_keys {
        if seen.insert(k.clone()) {
            out.push((k, None));
        }
    }

    let embed_keys: Vec<String> = sqlx::query_scalar(
        "SELECT thumbnail_key FROM plg_embeds_cache WHERE thumbnail_key IS NOT NULL AND thumbnail_key <> ''",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    for k in embed_keys {
        if seen.insert(k.clone()) {
            out.push((k, None));
        }
    }

    let export_keys: Vec<String> = sqlx::query_scalar(
        "SELECT storage_key FROM user_data_exports WHERE storage_key IS NOT NULL AND storage_key <> ''",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    for k in export_keys {
        if seen.insert(k.clone()) {
            out.push((k, None));
        }
    }

    Ok(out)
}

pub async fn run_storage_migrate(
    pool: &PgPool,
    from: &str,
    to: &str,
    cfg: &AppConfig,
    dry_run: bool,
    verify: bool,
) -> Result<StorageMigrateReport, anyhow::Error> {
    if from.eq_ignore_ascii_case(to) {
        anyhow::bail!("--from and --to backends must differ (both were '{from}')");
    }
    let src = build_named_blob_store(from, cfg)?;
    let dst = build_named_blob_store(to, cfg)?;
    let keys = collect_referenced_keys(pool).await?;

    let mut report = StorageMigrateReport {
        from_backend: from.to_ascii_lowercase(),
        to_backend: to.to_ascii_lowercase(),
        dry_run,
        total_keys: keys.len(),
        copied: 0,
        skipped_already_present: 0,
        missing_in_source: 0,
        verified_ok: 0,
        checksum_mismatches: 0,
        errors: Vec::new(),
    };

    for (key, expected_sha) in keys {
        if dst.exists(&key).await.unwrap_or(false) {
            report.skipped_already_present += 1;
            continue;
        }
        let Some(data) = src.get(&key).await? else {
            report.missing_in_source += 1;
            report.errors.push(format!("missing in source: {key}"));
            continue;
        };
        let src_sha = Sha256::digest(&data).to_vec();
        if let Some(ref exp) = expected_sha
            && &src_sha != exp
        {
            report.checksum_mismatches += 1;
            report
                .errors
                .push(format!("source sha256 mismatch for {key}"));
            continue;
        }
        if dry_run {
            report.copied += 1;
            continue;
        }
        dst.put(&key, data).await?;
        report.copied += 1;
        if verify {
            let Some(readback) = dst.get(&key).await? else {
                report.checksum_mismatches += 1;
                report
                    .errors
                    .push(format!("readback missing in destination: {key}"));
                continue;
            };
            let dst_sha = Sha256::digest(&readback).to_vec();
            if dst_sha == src_sha {
                report.verified_ok += 1;
            } else {
                report.checksum_mismatches += 1;
                report
                    .errors
                    .push(format!("destination sha256 mismatch for {key}"));
            }
        }
    }

    Ok(report)
}

pub async fn run_storage_verify(
    pool: &PgPool,
    cfg: &AppConfig,
) -> Result<StorageVerifyReport, anyhow::Error> {
    let (store, backend_label) = build_blob_store_from_app_config(cfg)?;
    let keys = collect_referenced_keys(pool).await?;

    let mut report = StorageVerifyReport {
        backend: backend_label,
        total_keys: keys.len(),
        present: 0,
        missing: 0,
        checksum_checked: 0,
        checksum_mismatches: 0,
        missing_keys: Vec::new(),
        mismatched_keys: Vec::new(),
        passed: true,
    };

    for (key, expected_sha) in keys {
        match store.get(&key).await? {
            None => {
                report.missing += 1;
                report.missing_keys.push(key);
            }
            Some(bytes) => {
                report.present += 1;
                if let Some(exp) = expected_sha {
                    report.checksum_checked += 1;
                    let actual = Sha256::digest(&bytes).to_vec();
                    if actual != exp {
                        report.checksum_mismatches += 1;
                        report.mismatched_keys.push(key);
                    }
                }
            }
        }
    }

    report.passed = report.missing == 0 && report.checksum_mismatches == 0;
    Ok(report)
}
