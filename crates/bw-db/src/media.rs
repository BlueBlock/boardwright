//! PostgreSQL repositories for attachments, avatars, and composer drafts (`user_drafts`).

use std::collections::HashMap;

use bw_core::types::{AttachmentId, BoardId, BodyFormat, PostId, TopicId, UserId};
use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};

use crate::error::DbError;

#[derive(Debug, Clone, FromRow)]
pub struct AttachmentRecord {
    pub id: i64,
    pub post_id: Option<i64>,
    pub uploader_id: Option<i64>,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub sha256: Vec<u8>,
    pub storage_key: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub thumbnail_key: Option<String>,
    pub download_count: i32,
    pub is_inline: bool,
    pub is_avatar: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AttachmentWithBoardRecord {
    pub id: i64,
    pub post_id: Option<i64>,
    pub pm_message_id: Option<i64>,
    pub board_id: Option<i64>,
    pub post_is_approved: Option<bool>,
    pub post_deleted_at: Option<DateTime<Utc>>,
    pub uploader_id: Option<i64>,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub storage_key: String,
    pub thumbnail_key: Option<String>,
    pub download_count: i32,
    pub is_inline: bool,
    pub is_avatar: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct DraftRecord {
    pub id: i64,
    pub user_id: i64,
    pub board_id: Option<i64>,
    pub topic_id: Option<i64>,
    pub subject: String,
    pub body_raw: String,
    pub body_format: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewAttachmentInput {
    pub uploader_id: UserId,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub sha256: Vec<u8>,
    pub storage_key: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub is_inline: bool,
    pub is_avatar: bool,
}

pub struct MediaRepo;

impl MediaRepo {
    /// Inserts an unattached draft attachment row (`post_id = NULL`) and sets its sharded key.
    pub async fn create_draft_attachment(
        pool: &PgPool,
        input: NewAttachmentInput,
    ) -> Result<AttachmentRecord, DbError> {
        let mut tx = pool.begin().await?;
        let inserted_id: i64 = sqlx::query_scalar(
            "INSERT INTO attachments (
                uploader_id, filename, mime_type, size_bytes, sha256,
                storage_key, width, height, is_inline, is_avatar
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
             RETURNING id",
        )
        .bind(input.uploader_id.0)
        .bind(&input.filename)
        .bind(&input.mime_type)
        .bind(input.size_bytes)
        .bind(&input.sha256)
        .bind(&input.storage_key)
        .bind(input.width)
        .bind(input.height)
        .bind(input.is_inline)
        .bind(input.is_avatar)
        .fetch_one(&mut *tx)
        .await?;

        let sha_hex = hex::encode(&input.sha256);
        let final_key = bw_core::blob::attachment_storage_key(AttachmentId(inserted_id), &sha_hex);

        let rec = sqlx::query_as::<_, AttachmentRecord>(
            "UPDATE attachments
             SET storage_key = $2
             WHERE id = $1
             RETURNING id, post_id, uploader_id, filename, mime_type, size_bytes, sha256,
                       storage_key, width, height, thumbnail_key, download_count,
                       is_inline, is_avatar, created_at",
        )
        .bind(inserted_id)
        .bind(&final_key)
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(rec)
    }

    /// Sets `thumbnail_key` on an attachment (e.g. client-captured video frame poster).
    pub async fn set_attachment_thumbnail_key(
        pool: &PgPool,
        attachment_id: AttachmentId,
        thumbnail_key: &str,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE attachments SET thumbnail_key = $2 WHERE id = $1")
            .bind(attachment_id.0)
            .bind(thumbnail_key)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Binds owned unattached draft attachments to `post_id` (prevents cross-user draft IDOR).
    pub async fn attach_drafts_to_post(
        pool: &PgPool,
        post_id: PostId,
        uploader_id: UserId,
        attachment_ids: &[AttachmentId],
    ) -> Result<u64, DbError> {
        if attachment_ids.is_empty() {
            return Ok(0);
        }
        let ids: Vec<i64> = attachment_ids.iter().map(|a| a.0).collect();
        let res = sqlx::query(
            "UPDATE attachments
             SET post_id = $1
             WHERE id = ANY($2)
               AND post_id IS NULL
               AND uploader_id = $3
               AND is_avatar = FALSE",
        )
        .bind(post_id.0)
        .bind(&ids)
        .bind(uploader_id.0)
        .execute(pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// Binds owned unattached draft attachments to a PM message (`BP-058`).
    pub async fn attach_drafts_to_pm_message(
        pool: &PgPool,
        pm_message_id: i64,
        uploader_id: UserId,
        attachment_ids: &[AttachmentId],
    ) -> Result<u64, DbError> {
        if attachment_ids.is_empty() {
            return Ok(0);
        }
        let ids: Vec<i64> = attachment_ids.iter().map(|a| a.0).collect();
        let res = sqlx::query(
            "UPDATE attachments
             SET pm_message_id = $1
             WHERE id = ANY($2)
               AND post_id IS NULL
               AND pm_message_id IS NULL
               AND uploader_id = $3
               AND is_avatar = FALSE",
        )
        .bind(pm_message_id)
        .bind(&ids)
        .bind(uploader_id.0)
        .execute(pool)
        .await?;
        Ok(res.rows_affected())
    }

    pub async fn list_attachments_for_pm_messages(
        pool: &PgPool,
        pm_message_ids: &[i64],
    ) -> Result<HashMap<i64, Vec<AttachmentRecord>>, DbError> {
        if pm_message_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query_as::<_, (i64, i64, Option<i64>, Option<i64>, String, String, i64, Vec<u8>, String, Option<i32>, Option<i32>, Option<String>, i32, bool, bool, DateTime<Utc>)>(
            "SELECT pm_message_id, id, post_id, uploader_id, filename, mime_type, size_bytes, sha256,
                    storage_key, width, height, thumbnail_key, download_count,
                    is_inline, is_avatar, created_at
             FROM attachments
             WHERE pm_message_id = ANY($1)
             ORDER BY id ASC",
        )
        .bind(pm_message_ids)
        .fetch_all(pool)
        .await?;

        let mut map: HashMap<i64, Vec<AttachmentRecord>> = HashMap::new();
        for (
            pm_mid,
            id,
            post_id,
            uploader_id,
            filename,
            mime_type,
            size_bytes,
            sha256,
            storage_key,
            width,
            height,
            thumbnail_key,
            download_count,
            is_inline,
            is_avatar,
            created_at,
        ) in rows
        {
            map.entry(pm_mid).or_default().push(AttachmentRecord {
                id,
                post_id,
                uploader_id,
                filename,
                mime_type,
                size_bytes,
                sha256,
                storage_key,
                width,
                height,
                thumbnail_key,
                download_count,
                is_inline,
                is_avatar,
                created_at,
            });
        }
        Ok(map)
    }

    /// Strict PM attachment authorization fence (`BP-058`):
    /// returns `true` ONLY if `user_id` is an active (not left) participant in the PM's conversation
    /// AND `pm_message_id > joined_at_pm_id`.
    pub async fn can_user_access_pm_attachment(
        pool: &PgPool,
        pm_message_id: i64,
        user_id: UserId,
    ) -> Result<bool, DbError> {
        let allowed: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1
                FROM pm_messages m
                JOIN pm_participants p
                  ON p.conversation_id = m.conversation_id
                 AND p.user_id = $2
                WHERE m.id = $1
                  AND p.is_deleted = FALSE
                  AND m.id > p.joined_at_pm_id
             )",
        )
        .bind(pm_message_id)
        .bind(user_id.0)
        .fetch_one(pool)
        .await?;
        Ok(allowed)
    }

    pub async fn list_attachments_for_posts(
        pool: &PgPool,
        post_ids: &[PostId],
    ) -> Result<HashMap<PostId, Vec<AttachmentRecord>>, DbError> {
        if post_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids: Vec<i64> = post_ids.iter().map(|p| p.0).collect();
        let rows = sqlx::query_as::<_, AttachmentRecord>(
            "SELECT id, post_id, uploader_id, filename, mime_type, size_bytes, sha256,
                    storage_key, width, height, thumbnail_key, download_count,
                    is_inline, is_avatar, created_at
             FROM attachments
             WHERE post_id = ANY($1)
             ORDER BY id ASC",
        )
        .bind(&ids)
        .fetch_all(pool)
        .await?;

        let mut map: HashMap<PostId, Vec<AttachmentRecord>> = HashMap::new();
        for row in rows {
            if let Some(pid) = row.post_id {
                map.entry(PostId(pid)).or_default().push(row);
            }
        }
        Ok(map)
    }

    /// Lists unattached draft attachments owned by `uploader_id` matching `attachment_ids`.
    pub async fn list_owned_draft_attachments(
        pool: &PgPool,
        uploader_id: UserId,
        attachment_ids: &[AttachmentId],
    ) -> Result<Vec<AttachmentRecord>, DbError> {
        if attachment_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = attachment_ids.iter().map(|a| a.0).collect();
        let rows = sqlx::query_as::<_, AttachmentRecord>(
            "SELECT id, post_id, uploader_id, filename, mime_type, size_bytes, sha256,
                    storage_key, width, height, thumbnail_key, download_count,
                    is_inline, is_avatar, created_at
             FROM attachments
             WHERE id = ANY($1)
               AND post_id IS NULL
               AND uploader_id = $2
               AND is_avatar = FALSE
             ORDER BY id ASC",
        )
        .bind(&ids)
        .bind(uploader_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Deletes specified attachments belonging to `post_id` and returns `(storage_key, thumbnail_key)`
    /// ONLY for keys no longer referenced by any remaining `attachments` row (ref-count safe).
    pub async fn delete_post_attachments(
        pool: &PgPool,
        post_id: PostId,
        attachment_ids: &[AttachmentId],
    ) -> Result<Vec<(String, Option<String>)>, DbError> {
        if attachment_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = attachment_ids.iter().map(|a| a.0).collect();
        let mut tx = pool.begin().await?;
        let deleted: Vec<(String, Option<String>)> = sqlx::query_as(
            "DELETE FROM attachments
             WHERE post_id = $1
               AND id = ANY($2)
               AND is_avatar = FALSE
             RETURNING storage_key, thumbnail_key",
        )
        .bind(post_id.0)
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;

        let mut safe_to_purge = Vec::new();
        for (sk, tk) in deleted {
            let remaining: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM attachments WHERE storage_key = $1")
                    .bind(&sk)
                    .fetch_one(&mut *tx)
                    .await?;
            if remaining == 0 {
                safe_to_purge.push((sk, tk));
            }
        }
        tx.commit().await?;
        Ok(safe_to_purge)
    }

    /// Deletes a single owned unattached draft attachment, returning its keys only if unreferenced.
    pub async fn delete_owned_draft_attachment(
        pool: &PgPool,
        uploader_id: UserId,
        attachment_id: AttachmentId,
    ) -> Result<Option<(String, Option<String>)>, DbError> {
        let mut tx = pool.begin().await?;
        let deleted: Option<(String, Option<String>)> = sqlx::query_as(
            "DELETE FROM attachments
             WHERE id = $1
               AND uploader_id = $2
               AND post_id IS NULL
               AND is_avatar = FALSE
             RETURNING storage_key, thumbnail_key",
        )
        .bind(attachment_id.0)
        .bind(uploader_id.0)
        .fetch_optional(&mut *tx)
        .await?;

        let Some((sk, tk)) = deleted else {
            tx.commit().await?;
            return Ok(None);
        };
        let remaining: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM attachments WHERE storage_key = $1")
                .bind(&sk)
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        if remaining == 0 {
            Ok(Some((sk, tk)))
        } else {
            Ok(None)
        }
    }

    pub async fn get_attachment_with_board(
        pool: &PgPool,
        attachment_id: AttachmentId,
    ) -> Result<Option<AttachmentWithBoardRecord>, DbError> {
        let rec = sqlx::query_as::<_, AttachmentWithBoardRecord>(
            "SELECT a.id, a.post_id, a.pm_message_id, p.board_id, p.is_approved AS post_is_approved,
                    p.deleted_at AS post_deleted_at, a.uploader_id, a.filename,
                    a.mime_type, a.size_bytes, a.storage_key, a.thumbnail_key,
                    a.download_count, a.is_inline, a.is_avatar
             FROM attachments a
             LEFT JOIN posts p ON p.id = a.post_id
             WHERE a.id = $1",
        )
        .bind(attachment_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn get_avatar_attachment(
        pool: &PgPool,
        user_id: UserId,
    ) -> Result<Option<AttachmentRecord>, DbError> {
        let rec = sqlx::query_as::<_, AttachmentRecord>(
            "SELECT a.id, a.post_id, a.uploader_id, a.filename, a.mime_type, a.size_bytes, a.sha256,
                    a.storage_key, a.width, a.height, a.thumbnail_key, a.download_count,
                    a.is_inline, a.is_avatar, a.created_at
             FROM users u
             JOIN attachments a ON a.id = u.avatar_attachment_id
             WHERE u.id = $1 AND a.is_avatar = TRUE",
        )
        .bind(user_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn increment_download_count(
        pool: &PgPool,
        attachment_id: AttachmentId,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE attachments SET download_count = download_count + 1 WHERE id = $1")
            .bind(attachment_id.0)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn upsert_draft(
        pool: &PgPool,
        user_id: UserId,
        board_id: Option<BoardId>,
        topic_id: Option<TopicId>,
        subject: &str,
        body_raw: &str,
        body_format: BodyFormat,
    ) -> Result<DraftRecord, DbError> {
        let fmt = match body_format {
            BodyFormat::Markdown => "markdown",
            BodyFormat::SmfBbcode => "smf_bbcode",
        };
        let rec = if let Some(tid) = topic_id {
            sqlx::query_as::<_, DraftRecord>(
                "INSERT INTO user_drafts (user_id, board_id, topic_id, subject, body_raw, body_format, updated_at)
                 VALUES ($1, $2, $3, $4, $5, $6, NOW())
                 ON CONFLICT (user_id, topic_id) WHERE topic_id IS NOT NULL DO UPDATE
                 SET subject = EXCLUDED.subject,
                     body_raw = EXCLUDED.body_raw,
                     body_format = EXCLUDED.body_format,
                     updated_at = NOW()
                 RETURNING id, user_id, board_id, topic_id, subject, body_raw, body_format, updated_at",
            )
            .bind(user_id.0)
            .bind(board_id.map(|b| b.0))
            .bind(tid.0)
            .bind(subject)
            .bind(body_raw)
            .bind(fmt)
            .fetch_one(pool)
            .await?
        } else if let Some(bid) = board_id {
            sqlx::query_as::<_, DraftRecord>(
                "INSERT INTO user_drafts (user_id, board_id, topic_id, subject, body_raw, body_format, updated_at)
                 VALUES ($1, $2, NULL, $3, $4, $5, NOW())
                 ON CONFLICT (user_id, board_id) WHERE topic_id IS NULL AND board_id IS NOT NULL DO UPDATE
                 SET subject = EXCLUDED.subject,
                     body_raw = EXCLUDED.body_raw,
                     body_format = EXCLUDED.body_format,
                     updated_at = NOW()
                 RETURNING id, user_id, board_id, topic_id, subject, body_raw, body_format, updated_at",
            )
            .bind(user_id.0)
            .bind(bid.0)
            .bind(subject)
            .bind(body_raw)
            .bind(fmt)
            .fetch_one(pool)
            .await?
        } else {
            return Err(DbError::InvalidInput(
                "draft requires board_id or topic_id".to_string(),
            ));
        };
        Ok(rec)
    }

    pub async fn get_draft(
        pool: &PgPool,
        user_id: UserId,
        board_id: Option<BoardId>,
        topic_id: Option<TopicId>,
    ) -> Result<Option<DraftRecord>, DbError> {
        let rec = if let Some(tid) = topic_id {
            sqlx::query_as::<_, DraftRecord>(
                "SELECT id, user_id, board_id, topic_id, subject, body_raw, body_format, updated_at
                 FROM user_drafts
                 WHERE user_id = $1 AND topic_id = $2",
            )
            .bind(user_id.0)
            .bind(tid.0)
            .fetch_optional(pool)
            .await?
        } else if let Some(bid) = board_id {
            sqlx::query_as::<_, DraftRecord>(
                "SELECT id, user_id, board_id, topic_id, subject, body_raw, body_format, updated_at
                 FROM user_drafts
                 WHERE user_id = $1 AND board_id = $2 AND topic_id IS NULL",
            )
            .bind(user_id.0)
            .bind(bid.0)
            .fetch_optional(pool)
            .await?
        } else {
            None
        };
        Ok(rec)
    }

    pub async fn delete_draft(
        pool: &PgPool,
        user_id: UserId,
        board_id: Option<BoardId>,
        topic_id: Option<TopicId>,
    ) -> Result<(), DbError> {
        if let Some(tid) = topic_id {
            sqlx::query("DELETE FROM user_drafts WHERE user_id = $1 AND topic_id = $2")
                .bind(user_id.0)
                .bind(tid.0)
                .execute(pool)
                .await?;
        } else if let Some(bid) = board_id {
            sqlx::query(
                "DELETE FROM user_drafts WHERE user_id = $1 AND board_id = $2 AND topic_id IS NULL",
            )
            .bind(user_id.0)
            .bind(bid.0)
            .execute(pool)
            .await?;
        }
        Ok(())
    }
}
