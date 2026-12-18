//! v1.5.6 repositories: Opt-In External Image Mirror Cache (`external_image_cache`, BP-021).

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct ExternalImageCacheRecord {
    pub url_hash: String,
    pub source_url: String,
    pub status: String,
    pub blob_key: Option<String>,
    pub content_type: Option<String>,
    pub byte_size: i64,
    pub failure_reason: String,
    pub retry_count: i32,
    pub next_retry_at: Option<DateTime<Utc>>,
    pub fetched_at: DateTime<Utc>,
    pub last_accessed_at: DateTime<Utc>,
}

pub struct ExternalImageCacheRepo;

impl ExternalImageCacheRepo {
    pub async fn get_by_hash(
        pool: &PgPool,
        url_hash: &str,
    ) -> Result<Option<ExternalImageCacheRecord>, DbError> {
        let rec = sqlx::query_as::<_, ExternalImageCacheRecord>(
            "SELECT url_hash, source_url, status, blob_key, content_type, byte_size,
                    failure_reason, retry_count, next_retry_at, fetched_at, last_accessed_at
             FROM external_image_cache
             WHERE url_hash = $1",
        )
        .bind(url_hash)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    /// Batch lookup of ready (`status = 'ok'`) cached external image hashes.
    pub async fn list_ok_by_hashes(
        pool: &PgPool,
        url_hashes: &[String],
    ) -> Result<HashMap<String, ExternalImageCacheRecord>, DbError> {
        if url_hashes.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query_as::<_, ExternalImageCacheRecord>(
            "SELECT url_hash, source_url, status, blob_key, content_type, byte_size,
                    failure_reason, retry_count, next_retry_at, fetched_at, last_accessed_at
             FROM external_image_cache
             WHERE url_hash = ANY($1)
               AND status = 'ok'
               AND blob_key IS NOT NULL",
        )
        .bind(url_hashes)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().map(|r| (r.url_hash.clone(), r)).collect())
    }

    pub async fn record_ok(
        pool: &PgPool,
        url_hash: &str,
        source_url: &str,
        blob_key: &str,
        content_type: &str,
        byte_size: i64,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO external_image_cache (
                url_hash, source_url, status, blob_key, content_type,
                byte_size, failure_reason, retry_count, next_retry_at,
                fetched_at, last_accessed_at
             )
             VALUES ($1, $2, 'ok', $3, $4, $5, '', 0, NULL, NOW(), NOW())
             ON CONFLICT (url_hash) DO UPDATE
             SET source_url = EXCLUDED.source_url,
                 status = 'ok',
                 blob_key = EXCLUDED.blob_key,
                 content_type = EXCLUDED.content_type,
                 byte_size = EXCLUDED.byte_size,
                 failure_reason = '',
                 retry_count = 0,
                 next_retry_at = NULL,
                 fetched_at = NOW(),
                 last_accessed_at = NOW()",
        )
        .bind(url_hash)
        .bind(source_url)
        .bind(blob_key)
        .bind(content_type)
        .bind(byte_size.max(0))
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Records a mirror fetch failure with exponential backoff (15m, 1h, 4h, 24h, capped at 7d).
    pub async fn record_failure(
        pool: &PgPool,
        url_hash: &str,
        source_url: &str,
        reason: &str,
    ) -> Result<(), DbError> {
        let existing_retries: i32 =
            sqlx::query_scalar("SELECT retry_count FROM external_image_cache WHERE url_hash = $1")
                .bind(url_hash)
                .fetch_optional(pool)
                .await?
                .unwrap_or(0);
        let next_retry_count = existing_retries.saturating_add(1);
        let backoff_mins: i64 = match next_retry_count {
            1 => 15,
            2 => 60,
            3 => 240,
            4 => 1440,
            _ => 10_080, // 7 days for permanently dead legacy URLs
        };
        let next_retry_at = Utc::now() + Duration::minutes(backoff_mins);
        let clean_reason: String = reason.trim().chars().take(240).collect();

        sqlx::query(
            "INSERT INTO external_image_cache (
                url_hash, source_url, status, blob_key, content_type,
                byte_size, failure_reason, retry_count, next_retry_at,
                fetched_at, last_accessed_at
             )
             VALUES ($1, $2, 'failed', NULL, NULL, 0, $3, $4, $5, NOW(), NOW())
             ON CONFLICT (url_hash) DO UPDATE
             SET status = CASE
                     WHEN external_image_cache.status = 'purged' THEN 'purged'
                     ELSE 'failed'
                 END,
                 failure_reason = EXCLUDED.failure_reason,
                 retry_count = EXCLUDED.retry_count,
                 next_retry_at = EXCLUDED.next_retry_at,
                 fetched_at = NOW()",
        )
        .bind(url_hash)
        .bind(source_url)
        .bind(&clean_reason)
        .bind(next_retry_count)
        .bind(next_retry_at)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Marks an external image entry as `purged` (preventing re-mirroring) and returns its `blob_key`
    /// if a blob needs to be deleted from `BlobStore`.
    pub async fn purge_by_hash(pool: &PgPool, url_hash: &str) -> Result<Option<String>, DbError> {
        let prev_key: Option<Option<String>> =
            sqlx::query_scalar("SELECT blob_key FROM external_image_cache WHERE url_hash = $1")
                .bind(url_hash)
                .fetch_optional(pool)
                .await?;

        sqlx::query(
            "UPDATE external_image_cache
             SET status = 'purged',
                 blob_key = NULL,
                 byte_size = 0,
                 failure_reason = 'Purged by administrator',
                 next_retry_at = NULL,
                 fetched_at = NOW()
             WHERE url_hash = $1",
        )
        .bind(url_hash)
        .execute(pool)
        .await?;

        Ok(prev_key.flatten())
    }

    pub async fn touch_accessed(pool: &PgPool, url_hash: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE external_image_cache SET last_accessed_at = NOW() WHERE url_hash = $1")
            .bind(url_hash)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn total_cached_bytes(pool: &PgPool) -> Result<i64, DbError> {
        let total: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(byte_size), 0)::bigint FROM external_image_cache WHERE status = 'ok'",
        )
        .fetch_one(pool)
        .await?;
        Ok(total)
    }

    pub async fn cache_summary(pool: &PgPool) -> Result<(i64, i64, i64), DbError> {
        let row: (i64, i64, i64) = sqlx::query_as(
            "SELECT
                COUNT(*) FILTER (WHERE status = 'ok')::bigint,
                COUNT(*) FILTER (WHERE status = 'failed')::bigint,
                COALESCE(SUM(byte_size) FILTER (WHERE status = 'ok'), 0)::bigint
             FROM external_image_cache",
        )
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    pub async fn list_recent(
        pool: &PgPool,
        limit: i64,
    ) -> Result<Vec<ExternalImageCacheRecord>, DbError> {
        let rows = sqlx::query_as::<_, ExternalImageCacheRecord>(
            "SELECT url_hash, source_url, status, blob_key, content_type, byte_size,
                    failure_reason, retry_count, next_retry_at, fetched_at, last_accessed_at
             FROM external_image_cache
             ORDER BY fetched_at DESC
             LIMIT $1",
        )
        .bind(limit.clamp(1, 200))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Lists posts whose `body_html_cache` contains an external `http(s)://` `<img` tag for backfill.
    pub async fn list_post_htmls_with_external_images(
        pool: &PgPool,
        limit: i64,
    ) -> Result<Vec<(i64, String)>, DbError> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT id, body_html_cache
             FROM posts
             WHERE deleted_at IS NULL
               AND is_approved = TRUE
               AND (body_html_cache ILIKE '%<img%http://%' OR body_html_cache ILIKE '%<img%https://%')
             ORDER BY id DESC
             LIMIT $1",
        )
        .bind(limit.clamp(1, 5000))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }
}
