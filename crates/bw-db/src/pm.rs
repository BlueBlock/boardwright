//! PostgreSQL repository for threaded Private Messages (`joined_at_pm_id` privacy fences & labels).

use bw_core::types::{BodyFormat, UserId};
use chrono::{DateTime, Utc};
use sqlx::types::ipnetwork::IpNetwork;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PmFolder {
    Inbox,
    Sent,
    Starred,
    Archived,
    Label(i64),
}

#[derive(Debug, Clone, FromRow)]
pub struct PmConversationSummary {
    pub id: i64,
    pub subject: String,
    pub message_count: i32,
    pub last_message_id: Option<i64>,
    pub last_message_at: DateTime<Utc>,
    pub last_read_pm_id: i64,
    pub joined_at_pm_id: i64,
    pub is_archived: bool,
    pub is_starred: bool,
    pub is_pinned: bool,
    pub is_locked: bool,
    pub unread: bool,
    pub last_sender_name: Option<String>,
    pub last_snippet: Option<String>,
    pub participant_names: Vec<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PmConversationHeader {
    pub id: i64,
    pub subject: String,
    pub created_by: Option<i64>,
    pub message_count: i32,
    pub last_message_id: Option<i64>,
    pub last_message_at: DateTime<Utc>,
    pub joined_at_pm_id: i64,
    pub last_read_pm_id: i64,
    pub is_archived: bool,
    pub is_starred: bool,
    pub is_pinned: bool,
    pub is_locked: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct PmMessageRecord {
    pub id: i64,
    pub conversation_id: i64,
    pub sender_id: Option<i64>,
    pub sender_name_snapshot: String,
    pub sender_username: Option<String>,
    pub sender_custom_title: Option<String>,
    pub sender_group_name: Option<String>,
    pub body_raw: String,
    pub body_format: String,
    pub body_html_cache: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PmParticipantInfo {
    pub user_id: i64,
    pub username: String,
    pub display_name: String,
    pub joined_at_pm_id: i64,
    pub is_deleted: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct PmLabelRecord {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub color: Option<String>,
    pub sort_order: i32,
}

pub struct CreatePmInput<'a> {
    pub sender_id: UserId,
    pub sender_name_snapshot: &'a str,
    pub recipient_ids: &'a [UserId],
    pub subject: &'a str,
    pub body_raw: &'a str,
    pub body_format: BodyFormat,
    pub body_html_cache: &'a str,
    pub ip_addr: Option<IpNetwork>,
}

pub struct ReplyPmInput<'a> {
    pub conversation_id: i64,
    pub sender_id: UserId,
    pub sender_name_snapshot: &'a str,
    pub body_raw: &'a str,
    pub body_format: BodyFormat,
    pub body_html_cache: &'a str,
    pub ip_addr: Option<IpNetwork>,
}

pub struct PmRepo;

impl PmRepo {
    pub async fn create_conversation(
        pool: &PgPool,
        input: CreatePmInput<'_>,
    ) -> Result<(i64, i64, Vec<UserId>), DbError> {
        let mut unique_recipients: Vec<i64> = Vec::new();
        for r in input.recipient_ids {
            if r.0 != input.sender_id.0 && !unique_recipients.contains(&r.0) {
                unique_recipients.push(r.0);
            }
        }
        if unique_recipients.is_empty() {
            return Err(DbError::InvalidInput(
                "At least one other recipient is required.".to_string(),
            ));
        }

        // Enforce ignore check: recipients who ignore sender block conversation creation
        let blocked_by: Option<i64> = sqlx::query_scalar(
            "SELECT user_id FROM user_ignores
             WHERE user_id = ANY($1) AND ignored_user_id = $2
             LIMIT 1",
        )
        .bind(&unique_recipients)
        .bind(input.sender_id.0)
        .fetch_optional(pool)
        .await?;
        if blocked_by.is_some() {
            return Err(DbError::InvalidInput(
                "One or more recipients cannot receive private messages from you.".to_string(),
            ));
        }

        let fmt_str = match input.body_format {
            BodyFormat::Markdown => "markdown",
            BodyFormat::SmfBbcode => "smf_bbcode",
        };

        let mut tx = pool.begin().await?;
        let conv_id: i64 = sqlx::query_scalar(
            "INSERT INTO pm_conversations (subject, created_by, message_count)
             VALUES ($1, $2, 1)
             RETURNING id",
        )
        .bind(input.subject.trim())
        .bind(input.sender_id.0)
        .fetch_one(&mut *tx)
        .await?;

        let msg_id: i64 = sqlx::query_scalar(
            "INSERT INTO pm_messages (
                conversation_id, sender_id, sender_name_snapshot,
                body_raw, body_format, body_html_cache, render_version, ip_addr
             )
             VALUES ($1, $2, $3, $4, $5, $6, 1, $7)
             RETURNING id",
        )
        .bind(conv_id)
        .bind(input.sender_id.0)
        .bind(input.sender_name_snapshot)
        .bind(input.body_raw)
        .bind(fmt_str)
        .bind(input.body_html_cache)
        .bind(input.ip_addr)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE pm_conversations SET last_message_id = $2, last_message_at = NOW() WHERE id = $1",
        )
        .bind(conv_id)
        .bind(msg_id)
        .execute(&mut *tx)
        .await?;

        // Insert sender (already read)
        sqlx::query(
            "INSERT INTO pm_participants (conversation_id, user_id, joined_at_pm_id, last_read_pm_id)
             VALUES ($1, $2, 0, $3)",
        )
        .bind(conv_id)
        .bind(input.sender_id.0)
        .bind(msg_id)
        .execute(&mut *tx)
        .await?;

        // Insert recipients (joined_at_pm_id = 0, last_read_pm_id = 0)
        for &rid in &unique_recipients {
            sqlx::query(
                "INSERT INTO pm_participants (conversation_id, user_id, joined_at_pm_id, last_read_pm_id)
                 VALUES ($1, $2, 0, 0)",
            )
            .bind(conv_id)
            .bind(rid)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok((
            conv_id,
            msg_id,
            unique_recipients.into_iter().map(UserId).collect(),
        ))
    }

    pub async fn reply_conversation(
        pool: &PgPool,
        input: ReplyPmInput<'_>,
    ) -> Result<(i64, Vec<UserId>), DbError> {
        let mut tx = pool.begin().await?;

        let active_participant: Option<bool> = sqlx::query_scalar(
            "SELECT is_deleted FROM pm_participants WHERE conversation_id = $1 AND user_id = $2 FOR UPDATE",
        )
        .bind(input.conversation_id)
        .bind(input.sender_id.0)
        .fetch_optional(&mut *tx)
        .await?;

        if active_participant != Some(false) {
            return Err(DbError::NotFound("Conversation not found".to_string()));
        }

        let is_locked: bool =
            sqlx::query_scalar("SELECT is_locked FROM pm_conversations WHERE id = $1")
                .bind(input.conversation_id)
                .fetch_one(&mut *tx)
                .await?;
        if is_locked {
            return Err(DbError::InvalidInput(
                "This conversation is locked and cannot receive new replies.".to_string(),
            ));
        }

        let other_ids: Vec<i64> = sqlx::query_scalar(
            "SELECT user_id FROM pm_participants
             WHERE conversation_id = $1 AND user_id <> $2 AND is_deleted = FALSE",
        )
        .bind(input.conversation_id)
        .bind(input.sender_id.0)
        .fetch_all(&mut *tx)
        .await?;

        let ignoring_ids: Vec<i64> = if other_ids.is_empty() {
            Vec::new()
        } else {
            sqlx::query_scalar(
                "SELECT user_id FROM user_ignores WHERE user_id = ANY($1) AND ignored_user_id = $2",
            )
            .bind(&other_ids)
            .bind(input.sender_id.0)
            .fetch_all(&mut *tx)
            .await?
        };

        if !other_ids.is_empty() && ignoring_ids.len() >= other_ids.len() {
            return Err(DbError::InvalidInput(
                "Recipients cannot receive private messages from you.".to_string(),
            ));
        }

        let fmt_str = match input.body_format {
            BodyFormat::Markdown => "markdown",
            BodyFormat::SmfBbcode => "smf_bbcode",
        };

        let msg_id: i64 = sqlx::query_scalar(
            "INSERT INTO pm_messages (
                conversation_id, sender_id, sender_name_snapshot,
                body_raw, body_format, body_html_cache, render_version, ip_addr
             )
             VALUES ($1, $2, $3, $4, $5, $6, 1, $7)
             RETURNING id",
        )
        .bind(input.conversation_id)
        .bind(input.sender_id.0)
        .bind(input.sender_name_snapshot)
        .bind(input.body_raw)
        .bind(fmt_str)
        .bind(input.body_html_cache)
        .bind(input.ip_addr)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE pm_conversations
             SET message_count = message_count + 1,
                 last_message_id = $2,
                 last_message_at = NOW()
             WHERE id = $1",
        )
        .bind(input.conversation_id)
        .bind(msg_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE pm_participants
             SET last_read_pm_id = GREATEST(last_read_pm_id, $3),
                 is_archived = FALSE
             WHERE conversation_id = $1 AND user_id = $2",
        )
        .bind(input.conversation_id)
        .bind(input.sender_id.0)
        .bind(msg_id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        let notify_recipients = other_ids
            .into_iter()
            .filter(|id| !ignoring_ids.contains(id))
            .map(UserId)
            .collect();
        Ok((msg_id, notify_recipients))
    }

    pub async fn add_participant(
        pool: &PgPool,
        conversation_id: i64,
        actor_id: UserId,
        target_user_id: UserId,
    ) -> Result<i64, DbError> {
        let mut tx = pool.begin().await?;

        let actor_deleted: Option<bool> = sqlx::query_scalar(
            "SELECT is_deleted FROM pm_participants WHERE conversation_id = $1 AND user_id = $2",
        )
        .bind(conversation_id)
        .bind(actor_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        if actor_deleted != Some(false) {
            return Err(DbError::NotFound("Conversation not found".to_string()));
        }

        let ignored: Option<i64> = sqlx::query_scalar(
            "SELECT user_id FROM user_ignores WHERE user_id = $1 AND ignored_user_id = $2",
        )
        .bind(target_user_id.0)
        .bind(actor_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        if ignored.is_some() {
            return Err(DbError::InvalidInput(
                "Target user cannot be added to this conversation.".to_string(),
            ));
        }

        // Strict privacy fence: newly added participant only sees messages strictly AFTER fence_pm_id
        let fence_pm_id: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(id), 0) FROM pm_messages WHERE conversation_id = $1",
        )
        .bind(conversation_id)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO pm_participants (conversation_id, user_id, joined_at_pm_id, last_read_pm_id, is_deleted, is_archived)
             VALUES ($1, $2, $3, $3, FALSE, FALSE)
             ON CONFLICT (conversation_id, user_id) DO UPDATE
             SET joined_at_pm_id = CASE WHEN pm_participants.is_deleted THEN $3 ELSE pm_participants.joined_at_pm_id END,
                 last_read_pm_id = GREATEST(pm_participants.last_read_pm_id, $3),
                 is_deleted = FALSE,
                 is_archived = FALSE",
        )
        .bind(conversation_id)
        .bind(target_user_id.0)
        .bind(fence_pm_id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(fence_pm_id)
    }

    pub async fn get_conversation_for_user(
        pool: &PgPool,
        conversation_id: i64,
        user_id: UserId,
    ) -> Result<Option<PmConversationHeader>, DbError> {
        let rec = sqlx::query_as::<_, PmConversationHeader>(
            "SELECT c.id, c.subject, c.created_by, c.message_count, c.last_message_id, c.last_message_at,
                    p.joined_at_pm_id, p.last_read_pm_id, p.is_archived,
                    p.is_starred, p.is_pinned, c.is_locked
             FROM pm_conversations c
             JOIN pm_participants p ON p.conversation_id = c.id AND p.user_id = $2
             WHERE c.id = $1 AND p.is_deleted = FALSE",
        )
        .bind(conversation_id)
        .bind(user_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn list_messages_for_user(
        pool: &PgPool,
        conversation_id: i64,
        user_id: UserId,
    ) -> Result<Vec<PmMessageRecord>, DbError> {
        // Strict `joined_at_pm_id` privacy fence: messages with id <= joined_at_pm_id are never returned!
        let rows = sqlx::query_as::<_, PmMessageRecord>(
            "SELECT m.id, m.conversation_id, m.sender_id, m.sender_name_snapshot,
                    u.username AS sender_username,
                    u.custom_title AS sender_custom_title,
                    g.name AS sender_group_name,
                    m.body_raw, m.body_format, m.body_html_cache, m.created_at
             FROM pm_messages m
             JOIN pm_participants p ON p.conversation_id = m.conversation_id AND p.user_id = $2
             LEFT JOIN users u ON u.id = m.sender_id
             LEFT JOIN groups g ON g.id = u.primary_group_id
             WHERE m.conversation_id = $1
               AND p.is_deleted = FALSE
               AND m.id > p.joined_at_pm_id
             ORDER BY m.id ASC",
        )
        .bind(conversation_id)
        .bind(user_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_message_for_participant(
        pool: &PgPool,
        message_id: i64,
        user_id: UserId,
    ) -> Result<Option<PmMessageRecord>, DbError> {
        let rec = sqlx::query_as::<_, PmMessageRecord>(
            "SELECT m.id, m.conversation_id, m.sender_id, m.sender_name_snapshot,
                    u.username AS sender_username,
                    u.custom_title AS sender_custom_title,
                    g.name AS sender_group_name,
                    m.body_raw, m.body_format, m.body_html_cache, m.created_at
             FROM pm_messages m
             JOIN pm_participants p ON p.conversation_id = m.conversation_id AND p.user_id = $2
             LEFT JOIN users u ON u.id = m.sender_id
             LEFT JOIN groups g ON g.id = u.primary_group_id
             WHERE m.id = $1
               AND p.is_deleted = FALSE
               AND m.id > p.joined_at_pm_id",
        )
        .bind(message_id)
        .bind(user_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn list_participants(
        pool: &PgPool,
        conversation_id: i64,
    ) -> Result<Vec<PmParticipantInfo>, DbError> {
        let rows = sqlx::query_as::<_, PmParticipantInfo>(
            "SELECT p.user_id, u.username, u.display_name, p.joined_at_pm_id, p.is_deleted
             FROM pm_participants p
             JOIN users u ON u.id = p.user_id
             WHERE p.conversation_id = $1
             ORDER BY p.joined_at ASC, p.user_id ASC",
        )
        .bind(conversation_id)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn mark_conversation_read(
        pool: &PgPool,
        conversation_id: i64,
        user_id: UserId,
        max_visible_pm_id: i64,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE pm_participants p
             SET last_read_pm_id = GREATEST(
                 p.last_read_pm_id,
                 LEAST($3, COALESCE((SELECT MAX(id) FROM pm_messages WHERE conversation_id = $1), 0))
             )
             WHERE p.conversation_id = $1 AND p.user_id = $2",
        )
        .bind(conversation_id)
        .bind(user_id.0)
        .bind(max_visible_pm_id)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn list_conversations(
        pool: &PgPool,
        user_id: UserId,
        folder: PmFolder,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<PmConversationSummary>, DbError> {
        let (is_archived_filter, require_sent, require_starred, label_id_opt) = match folder {
            PmFolder::Inbox => (Some(false), false, false, None),
            PmFolder::Sent => (None, true, false, None),
            PmFolder::Starred => (None, false, true, None),
            PmFolder::Archived => (Some(true), false, false, None),
            PmFolder::Label(lid) => (None, false, false, Some(lid)),
        };

        let rows = sqlx::query_as::<_, PmConversationSummary>(
            "SELECT c.id, c.subject, c.message_count, c.last_message_id, c.last_message_at,
                    p.last_read_pm_id, p.joined_at_pm_id, p.is_archived,
                    p.is_starred, p.is_pinned, c.is_locked,
                    (c.last_message_id IS NOT NULL AND c.last_message_id > GREATEST(p.last_read_pm_id, p.joined_at_pm_id)) AS unread,
                    CASE WHEN lm.id IS NOT NULL AND lm.id > p.joined_at_pm_id THEN lm.sender_name_snapshot ELSE NULL END AS last_sender_name,
                    CASE WHEN lm.id IS NOT NULL AND lm.id > p.joined_at_pm_id THEN LEFT(lm.body_raw, 140) ELSE NULL END AS last_snippet,
                    COALESCE(
                        ARRAY(
                            SELECT u.display_name
                            FROM pm_participants p2
                            JOIN users u ON u.id = p2.user_id
                            WHERE p2.conversation_id = c.id AND p2.is_deleted = FALSE
                            ORDER BY p2.joined_at ASC, u.id ASC
                        ),
                        ARRAY[]::TEXT[]
                    ) AS participant_names
             FROM pm_participants p
             JOIN pm_conversations c ON c.id = p.conversation_id
             LEFT JOIN pm_messages lm ON lm.id = c.last_message_id
             WHERE p.user_id = $1
               AND p.is_deleted = FALSE
               AND ($2::bool IS NULL OR p.is_archived = $2)
               AND (NOT $3 OR EXISTS (
                   SELECT 1 FROM pm_messages m
                   WHERE m.conversation_id = c.id AND m.sender_id = $1 AND m.id > p.joined_at_pm_id
               ))
               AND (NOT $4 OR p.is_starred = TRUE)
               AND ($5::bigint IS NULL OR EXISTS (
                   SELECT 1 FROM pm_conversation_labels l
                   WHERE l.conversation_id = c.id AND l.user_id = $1 AND l.label_id = $5
               ))
             ORDER BY p.is_pinned DESC, c.last_message_at DESC, c.id DESC
             LIMIT $6 OFFSET $7",
        )
        .bind(user_id.0)
        .bind(is_archived_filter)
        .bind(require_sent)
        .bind(require_starred)
        .bind(label_id_opt)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn unread_pm_count(pool: &PgPool, user_id: UserId) -> Result<i64, DbError> {
        let cnt: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)
             FROM pm_participants p
             JOIN pm_conversations c ON c.id = p.conversation_id
             WHERE p.user_id = $1
               AND p.is_deleted = FALSE
               AND p.is_archived = FALSE
               AND c.last_message_id IS NOT NULL
               AND c.last_message_id > GREATEST(p.last_read_pm_id, p.joined_at_pm_id)",
        )
        .bind(user_id.0)
        .fetch_one(pool)
        .await?;
        Ok(cnt)
    }

    pub async fn set_archived(
        pool: &PgPool,
        conversation_id: i64,
        user_id: UserId,
        archived: bool,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE pm_participants SET is_archived = $3 WHERE conversation_id = $1 AND user_id = $2",
        )
        .bind(conversation_id)
        .bind(user_id.0)
        .bind(archived)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn set_starred(
        pool: &PgPool,
        conversation_id: i64,
        user_id: UserId,
        starred: bool,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE pm_participants SET is_starred = $3 WHERE conversation_id = $1 AND user_id = $2 AND is_deleted = FALSE",
        )
        .bind(conversation_id)
        .bind(user_id.0)
        .bind(starred)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn set_pinned(
        pool: &PgPool,
        conversation_id: i64,
        user_id: UserId,
        pinned: bool,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE pm_participants SET is_pinned = $3 WHERE conversation_id = $1 AND user_id = $2 AND is_deleted = FALSE",
        )
        .bind(conversation_id)
        .bind(user_id.0)
        .bind(pinned)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn set_locked(
        pool: &PgPool,
        conversation_id: i64,
        locked: bool,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE pm_conversations SET is_locked = $2 WHERE id = $1")
            .bind(conversation_id)
            .bind(locked)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn leave_conversation(
        pool: &PgPool,
        conversation_id: i64,
        user_id: UserId,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE pm_participants SET is_deleted = TRUE WHERE conversation_id = $1 AND user_id = $2",
        )
        .bind(conversation_id)
        .bind(user_id.0)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn list_labels(
        pool: &PgPool,
        user_id: UserId,
    ) -> Result<Vec<PmLabelRecord>, DbError> {
        let rows = sqlx::query_as::<_, PmLabelRecord>(
            "SELECT id, user_id, name, color, sort_order
             FROM pm_labels
             WHERE user_id = $1
             ORDER BY sort_order ASC, id ASC",
        )
        .bind(user_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn create_label(
        pool: &PgPool,
        user_id: UserId,
        name: &str,
        color: Option<&str>,
    ) -> Result<PmLabelRecord, DbError> {
        let clean = name.trim();
        if clean.is_empty() {
            return Err(DbError::InvalidInput(
                "Label name cannot be empty.".to_string(),
            ));
        }
        let rec = sqlx::query_as::<_, PmLabelRecord>(
            "INSERT INTO pm_labels (user_id, name, color)
             VALUES ($1, $2, $3)
             ON CONFLICT (user_id, LOWER(name)) DO UPDATE SET color = EXCLUDED.color
             RETURNING id, user_id, name, color, sort_order",
        )
        .bind(user_id.0)
        .bind(clean)
        .bind(color)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn delete_label(
        pool: &PgPool,
        user_id: UserId,
        label_id: i64,
    ) -> Result<(), DbError> {
        sqlx::query("DELETE FROM pm_labels WHERE id = $1 AND user_id = $2")
            .bind(label_id)
            .bind(user_id.0)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn list_conversation_label_ids(
        pool: &PgPool,
        conversation_id: i64,
        user_id: UserId,
    ) -> Result<Vec<i64>, DbError> {
        let rows = sqlx::query_scalar(
            "SELECT label_id FROM pm_conversation_labels WHERE conversation_id = $1 AND user_id = $2",
        )
        .bind(conversation_id)
        .bind(user_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn set_conversation_labels(
        pool: &PgPool,
        conversation_id: i64,
        user_id: UserId,
        label_ids: &[i64],
    ) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query(
            "DELETE FROM pm_conversation_labels WHERE conversation_id = $1 AND user_id = $2",
        )
        .bind(conversation_id)
        .bind(user_id.0)
        .execute(&mut *tx)
        .await?;

        for &lid in label_ids {
            sqlx::query(
                "INSERT INTO pm_conversation_labels (conversation_id, user_id, label_id)
                 SELECT $1, $2, l.id FROM pm_labels l WHERE l.id = $3 AND l.user_id = $2
                 ON CONFLICT DO NOTHING",
            )
            .bind(conversation_id)
            .bind(user_id.0)
            .bind(lid)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
