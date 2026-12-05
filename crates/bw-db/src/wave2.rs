//! Wave 2 repositories: Private Staff Notes, New-Member Probation settings,
//! and self-serve "Download My Data" ZIP export tracking.

use bw_core::types::UserId;
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;
use crate::settings::SettingsRepo;

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct StaffNoteRecord {
    pub id: i64,
    pub target_type: String,
    pub target_id: i64,
    pub author_id: Option<i64>,
    pub author_name_snapshot: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct UserDataExportRecord {
    pub id: i64,
    pub user_id: i64,
    pub status: String,
    pub storage_key: Option<String>,
    pub byte_size: i64,
    pub error_message: String,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy)]
pub struct ProbationPolicy {
    /// Accounts with `post_count < post_threshold` are in new-member probation (`0` = off).
    pub post_threshold: i32,
    /// When `true`, only posts containing external links (`http://`/`https://`) are auto-held
    /// during probation; when `false`, *all* posts during probation are held for approval.
    pub links_only: bool,
}

impl ProbationPolicy {
    pub async fn load(pool: &PgPool) -> Result<Self, DbError> {
        let threshold = SettingsRepo::get_raw(pool, "security.probation_post_threshold")
            .await?
            .and_then(|v| v.as_i64())
            .and_then(|n| i32::try_from(n.clamp(0, 100)).ok())
            .unwrap_or(0);
        let links_only = SettingsRepo::get_raw(pool, "security.probation_block_links")
            .await?
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        Ok(Self {
            post_threshold: threshold,
            links_only,
        })
    }

    /// Returns `true` if the post should be held for moderator approval under probation policy.
    #[must_use]
    pub fn should_hold_post(
        &self,
        user_post_count: i32,
        is_staff_or_admin: bool,
        body_raw: &str,
    ) -> bool {
        if self.post_threshold <= 0 || is_staff_or_admin || user_post_count >= self.post_threshold {
            return false;
        }
        if self.links_only {
            let lower = body_raw.to_ascii_lowercase();
            lower.contains("http://") || lower.contains("https://") || lower.contains("[url")
        } else {
            true
        }
    }
}

pub struct StaffNoteRepo;

impl StaffNoteRepo {
    pub async fn create(
        pool: &PgPool,
        target_type: &str,
        target_id: i64,
        author_id: UserId,
        author_name: &str,
        body: &str,
    ) -> Result<StaffNoteRecord, DbError> {
        if !matches!(target_type, "user" | "topic") {
            return Err(DbError::InvalidInput(
                "Invalid staff note target".to_string(),
            ));
        }
        let clean: String = body.trim().chars().take(4000).collect();
        if clean.is_empty() {
            return Err(DbError::InvalidInput(
                "Staff note cannot be empty.".to_string(),
            ));
        }
        let rec = sqlx::query_as::<_, StaffNoteRecord>(
            "INSERT INTO staff_notes (target_type, target_id, author_id, author_name_snapshot, body)
             VALUES ($1, $2, $3, $4, $5)
             RETURNING id, target_type, target_id, author_id, author_name_snapshot, body, created_at",
        )
        .bind(target_type)
        .bind(target_id)
        .bind(author_id.0)
        .bind(author_name)
        .bind(clean)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn list_for_target(
        pool: &PgPool,
        target_type: &str,
        target_id: i64,
    ) -> Result<Vec<StaffNoteRecord>, DbError> {
        let rows = sqlx::query_as::<_, StaffNoteRecord>(
            "SELECT id, target_type, target_id, author_id, author_name_snapshot, body, created_at
             FROM staff_notes
             WHERE target_type = $1 AND target_id = $2
             ORDER BY created_at DESC, id DESC
             LIMIT 50",
        )
        .bind(target_type)
        .bind(target_id)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn delete(pool: &PgPool, note_id: i64) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM staff_notes WHERE id = $1")
            .bind(note_id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }
}

pub struct DataExportRepo;

impl DataExportRepo {
    pub async fn create_pending(
        pool: &PgPool,
        user_id: UserId,
    ) -> Result<UserDataExportRecord, DbError> {
        let rec = sqlx::query_as::<_, UserDataExportRecord>(
            "INSERT INTO user_data_exports (user_id, status)
             VALUES ($1, 'pending')
             RETURNING id, user_id, status, storage_key, byte_size, error_message,
                       expires_at, created_at, completed_at",
        )
        .bind(user_id.0)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn mark_ready(
        pool: &PgPool,
        export_id: i64,
        storage_key: &str,
        byte_size: i64,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE user_data_exports
             SET status = 'ready', storage_key = $2, byte_size = $3, completed_at = NOW(), error_message = ''
             WHERE id = $1",
        )
        .bind(export_id)
        .bind(storage_key)
        .bind(byte_size)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn mark_failed(pool: &PgPool, export_id: i64, err: &str) -> Result<(), DbError> {
        let clean: String = err.chars().take(500).collect();
        sqlx::query(
            "UPDATE user_data_exports
             SET status = 'failed', error_message = $2, completed_at = NOW()
             WHERE id = $1",
        )
        .bind(export_id)
        .bind(clean)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn get(
        pool: &PgPool,
        export_id: i64,
    ) -> Result<Option<UserDataExportRecord>, DbError> {
        let rec = sqlx::query_as::<_, UserDataExportRecord>(
            "SELECT id, user_id, status, storage_key, byte_size, error_message,
                    expires_at, created_at, completed_at
             FROM user_data_exports
             WHERE id = $1",
        )
        .bind(export_id)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn list_for_user(
        pool: &PgPool,
        user_id: UserId,
    ) -> Result<Vec<UserDataExportRecord>, DbError> {
        let rows = sqlx::query_as::<_, UserDataExportRecord>(
            "SELECT id, user_id, status, storage_key, byte_size, error_message,
                    expires_at, created_at, completed_at
             FROM user_data_exports
             WHERE user_id = $1
             ORDER BY id DESC
             LIMIT 10",
        )
        .bind(user_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }
}
