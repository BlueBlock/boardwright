//! Batch B (v1.5.3) repositories: Per-Board 1-5 Star Topic Ratings (BP-009),
//! Per-User Login IP Allowlist (BP-010), and Self-Hosted Local GIF/Sticker Packs (BP-011).

use std::collections::HashMap;

use bw_core::types::{BoardId, TopicId, UserId};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct TopicRatingSummary {
    pub avg: f32,
    pub count: i32,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct LocalGifRecord {
    pub id: i64,
    pub slug: String,
    pub title: String,
    pub tags: String,
    pub mime_type: String,
    pub storage_key: String,
    pub created_at: DateTime<Utc>,
}

pub struct TopicRatingRepo;

impl TopicRatingRepo {
    pub async fn is_enabled_for_board(pool: &PgPool, board_id: BoardId) -> Result<bool, DbError> {
        let enabled: Option<bool> =
            sqlx::query_scalar("SELECT enable_topic_ratings FROM boards WHERE id = $1")
                .bind(board_id.0)
                .fetch_optional(pool)
                .await?;
        Ok(enabled.unwrap_or(false))
    }

    pub async fn set_board_enabled(
        pool: &PgPool,
        board_id: BoardId,
        enabled: bool,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE boards SET enable_topic_ratings = $2 WHERE id = $1")
            .bind(board_id.0)
            .bind(enabled)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn load_board_enabled_map(pool: &PgPool) -> Result<HashMap<i64, bool>, DbError> {
        let rows: Vec<(i64, bool)> = sqlx::query_as("SELECT id, enable_topic_ratings FROM boards")
            .fetch_all(pool)
            .await?;
        Ok(rows.into_iter().collect())
    }

    pub async fn load_topic_summaries(
        pool: &PgPool,
        topic_ids: &[i64],
    ) -> Result<HashMap<i64, TopicRatingSummary>, DbError> {
        if topic_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(i64, f32, i32)> = sqlx::query_as(
            "SELECT id, rating_avg, rating_count
             FROM topics
             WHERE id = ANY($1)",
        )
        .bind(topic_ids)
        .fetch_all(pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, avg, count)| (id, TopicRatingSummary { avg, count }))
            .collect())
    }

    pub async fn get_user_rating(
        pool: &PgPool,
        topic_id: TopicId,
        user_id: UserId,
    ) -> Result<Option<i16>, DbError> {
        let rating: Option<i16> = sqlx::query_scalar(
            "SELECT rating FROM topic_ratings WHERE topic_id = $1 AND user_id = $2",
        )
        .bind(topic_id.0)
        .bind(user_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(rating)
    }

    /// Sets a user's 1..=5 rating (or clears it when `rating` is `None`) and updates
    /// denormalized `topics.rating_avg` / `topics.rating_count` transactionally.
    pub async fn set_or_clear_rating(
        pool: &PgPool,
        topic_id: TopicId,
        user_id: UserId,
        rating: Option<i16>,
    ) -> Result<TopicRatingSummary, DbError> {
        let mut tx = pool.begin().await?;
        if let Some(val) = rating {
            let clamped = val.clamp(1, 5);
            sqlx::query(
                "INSERT INTO topic_ratings (topic_id, user_id, rating, updated_at)
                 VALUES ($1, $2, $3, NOW())
                 ON CONFLICT (topic_id, user_id) DO UPDATE
                 SET rating = EXCLUDED.rating, updated_at = NOW()",
            )
            .bind(topic_id.0)
            .bind(user_id.0)
            .bind(clamped)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query("DELETE FROM topic_ratings WHERE topic_id = $1 AND user_id = $2")
                .bind(topic_id.0)
                .bind(user_id.0)
                .execute(&mut *tx)
                .await?;
        }

        let (avg, count): (f32, i32) = sqlx::query_as(
            "SELECT COALESCE(AVG(rating)::real, 0::real), COUNT(*)::integer
             FROM topic_ratings
             WHERE topic_id = $1",
        )
        .bind(topic_id.0)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query("UPDATE topics SET rating_avg = $2, rating_count = $3 WHERE id = $1")
            .bind(topic_id.0)
            .bind(avg)
            .bind(count)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(TopicRatingSummary { avg, count })
    }
}

pub struct IpAllowlistRepo;

impl IpAllowlistRepo {
    pub async fn get_allowed_cidrs(pool: &PgPool, user_id: UserId) -> Result<Vec<String>, DbError> {
        let cidrs: Option<Vec<String>> =
            sqlx::query_scalar("SELECT allowed_login_cidrs FROM users WHERE id = $1")
                .bind(user_id.0)
                .fetch_optional(pool)
                .await?;
        Ok(cidrs.unwrap_or_default())
    }

    pub async fn set_allowed_cidrs(
        pool: &PgPool,
        user_id: UserId,
        cidrs: &[String],
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE users SET allowed_login_cidrs = $2 WHERE id = $1")
            .bind(user_id.0)
            .bind(cidrs)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn count_by_user_ids(
        pool: &PgPool,
        user_ids: &[i64],
    ) -> Result<HashMap<i64, usize>, DbError> {
        if user_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(i64, i32)> = sqlx::query_as(
            "SELECT id, COALESCE(array_length(allowed_login_cidrs, 1), 0)
             FROM users
             WHERE id = ANY($1)",
        )
        .bind(user_ids)
        .fetch_all(pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, cnt)| (id, usize::try_from(cnt).unwrap_or(0)))
            .collect())
    }
}

pub struct LocalGifRepo;

impl LocalGifRepo {
    pub async fn upsert(
        pool: &PgPool,
        slug: &str,
        title: &str,
        tags: &str,
        mime_type: &str,
        storage_key: &str,
    ) -> Result<LocalGifRecord, DbError> {
        let rec = sqlx::query_as::<_, LocalGifRecord>(
            "INSERT INTO local_gifs (slug, title, tags, mime_type, storage_key)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (slug) DO UPDATE
             SET title = EXCLUDED.title,
                 tags = EXCLUDED.tags,
                 mime_type = EXCLUDED.mime_type,
                 storage_key = EXCLUDED.storage_key
             RETURNING id, slug, title, tags, mime_type, storage_key, created_at",
        )
        .bind(slug)
        .bind(title)
        .bind(tags)
        .bind(mime_type)
        .bind(storage_key)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn list(
        pool: &PgPool,
        query: Option<&str>,
        limit: i64,
    ) -> Result<Vec<LocalGifRecord>, DbError> {
        let clean = query.unwrap_or("").trim();
        let rows = if clean.is_empty() {
            sqlx::query_as::<_, LocalGifRecord>(
                "SELECT id, slug, title, tags, mime_type, storage_key, created_at
                 FROM local_gifs
                 ORDER BY created_at DESC, id DESC
                 LIMIT $1",
            )
            .bind(limit.clamp(1, 100))
            .fetch_all(pool)
            .await?
        } else {
            let pattern = format!("%{}%", clean.to_ascii_lowercase());
            sqlx::query_as::<_, LocalGifRecord>(
                "SELECT id, slug, title, tags, mime_type, storage_key, created_at
                 FROM local_gifs
                 WHERE lower(title) LIKE $1 OR lower(tags) LIKE $1 OR lower(slug) LIKE $1
                 ORDER BY created_at DESC, id DESC
                 LIMIT $2",
            )
            .bind(pattern)
            .bind(limit.clamp(1, 100))
            .fetch_all(pool)
            .await?
        };
        Ok(rows)
    }

    pub async fn count_all(pool: &PgPool) -> Result<i64, DbError> {
        let cnt: i64 = sqlx::query_scalar("SELECT COUNT(*)::bigint FROM local_gifs")
            .fetch_one(pool)
            .await?;
        Ok(cnt)
    }

    pub async fn find_by_storage_filename(
        pool: &PgPool,
        filename: &str,
    ) -> Result<Option<LocalGifRecord>, DbError> {
        let key = format!("gifs/{filename}");
        let rec = sqlx::query_as::<_, LocalGifRecord>(
            "SELECT id, slug, title, tags, mime_type, storage_key, created_at
             FROM local_gifs
             WHERE storage_key = $1",
        )
        .bind(key)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn delete(pool: &PgPool, id: i64) -> Result<Option<String>, DbError> {
        let key: Option<String> =
            sqlx::query_scalar("DELETE FROM local_gifs WHERE id = $1 RETURNING storage_key")
                .bind(id)
                .fetch_optional(pool)
                .await?;
        Ok(key)
    }
}
