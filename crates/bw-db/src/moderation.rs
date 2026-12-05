//! PostgreSQL repositories for moderation actions, approval queues, reports, warnings, bans, and audit log.

use bw_core::types::{BoardId, PostId, TopicId, UserId};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::types::ipnetwork::IpNetwork;
use sqlx::{FromRow, PgPool, Postgres, Transaction};

use crate::error::DbError;
use crate::forum::PostWithAuthorRecord;
use crate::settings::DeletionMode;

#[derive(Debug, Clone, FromRow)]
pub struct AuditLogRecord {
    pub id: i64,
    pub actor_id: Option<i64>,
    pub actor_name_snapshot: String,
    pub action: String,
    pub target_type: String,
    pub target_id: Option<i64>,
    pub ip_addr: Option<IpNetwork>,
    pub metadata: Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ModDashboardCounts {
    pub unapproved_topics: i64,
    pub unapproved_posts: i64,
    pub pending_users: i64,
    pub open_reports: i64,
    pub active_bans: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct UnapprovedTopicItem {
    pub id: i64,
    pub board_id: i64,
    pub board_name: String,
    pub title: String,
    pub slug: String,
    pub author_name_snapshot: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct UnapprovedPostItem {
    pub id: i64,
    pub topic_id: i64,
    pub topic_title: String,
    pub board_id: i64,
    pub board_name: String,
    pub author_name_snapshot: String,
    pub body_raw: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PendingUserItem {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub email: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ReportSummaryRecord {
    pub id: i64,
    pub target_type: String,
    pub target_id: i64,
    pub board_id: Option<i64>,
    pub reporter_name: Option<String>,
    pub reason: String,
    pub status: String,
    pub resolved_by_name: Option<String>,
    pub resolved_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ReportCommentRecord {
    pub id: i64,
    pub report_id: i64,
    pub author_id: Option<i64>,
    pub author_name: Option<String>,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WarningRecord {
    pub id: i64,
    pub user_id: i64,
    pub username: String,
    pub display_name: String,
    pub issuer_id: Option<i64>,
    pub issuer_name: Option<String>,
    pub post_id: Option<i64>,
    pub points: i16,
    pub reason: String,
    pub staff_notes: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct BanRuleView {
    pub id: i64,
    pub ban_id: i64,
    pub scope: String,
    pub reason: String,
    pub staff_notes: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub rule_type: Option<String>,
    pub target_user_id: Option<i64>,
    pub target_username: Option<String>,
    pub email_pattern: Option<String>,
    pub ip_cidr: Option<IpNetwork>,
}

#[derive(Debug, Clone, FromRow)]
pub struct TopicReplyBanEntry {
    pub topic_id: i64,
    pub user_id: i64,
    pub username: String,
    pub display_name: String,
    pub reason: String,
    pub expires_at: Option<DateTime<Utc>>,
}

pub struct AuditRepo;

impl AuditRepo {
    #[allow(clippy::too_many_arguments)]
    pub async fn record(
        pool: &PgPool,
        actor_id: Option<UserId>,
        actor_name: &str,
        action: &str,
        target_type: &str,
        target_id: Option<i64>,
        ip_addr: Option<IpNetwork>,
        metadata: Value,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO audit_log (actor_id, actor_name_snapshot, action, target_type, target_id, ip_addr, metadata)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(actor_id.map(|u| u.0))
        .bind(actor_name)
        .bind(action)
        .bind(target_type)
        .bind(target_id)
        .bind(ip_addr)
        .bind(metadata)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn list(
        pool: &PgPool,
        action_filter: Option<&str>,
        target_type_filter: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<AuditLogRecord>, DbError> {
        let act = action_filter.map(str::trim).filter(|s| !s.is_empty());
        let tt = target_type_filter.map(str::trim).filter(|s| !s.is_empty());
        let rows = sqlx::query_as::<_, AuditLogRecord>(
            "SELECT id, actor_id, actor_name_snapshot, action, target_type, target_id, ip_addr, metadata, created_at
             FROM audit_log
             WHERE ($1::text IS NULL OR action = $1)
               AND ($2::text IS NULL OR target_type = $2)
             ORDER BY created_at DESC, id DESC
             LIMIT $3 OFFSET $4",
        )
        .bind(act)
        .bind(tt)
        .bind(limit.clamp(1, 200))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }
}

async fn recalc_topic_tx(tx: &mut Transaction<'_, Postgres>, topic_id: i64) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE topics t
         SET first_post_id = sub.first_pid,
             last_post_id = sub.last_pid,
             last_post_at = COALESCE(sub.last_at, t.created_at),
             reply_count = GREATEST(0, sub.visible_cnt - 1),
             updated_at = NOW()
         FROM (
             SELECT
                 (SELECT id FROM posts WHERE topic_id = $1 AND deleted_at IS NULL AND is_approved = TRUE ORDER BY created_at ASC, id ASC LIMIT 1) AS first_pid,
                 (SELECT id FROM posts WHERE topic_id = $1 AND deleted_at IS NULL AND is_approved = TRUE ORDER BY created_at DESC, id DESC LIMIT 1) AS last_pid,
                 (SELECT created_at FROM posts WHERE topic_id = $1 AND deleted_at IS NULL AND is_approved = TRUE ORDER BY created_at DESC, id DESC LIMIT 1) AS last_at,
                 (SELECT COUNT(*)::int FROM posts WHERE topic_id = $1 AND deleted_at IS NULL AND is_approved = TRUE) AS visible_cnt
         ) sub
         WHERE t.id = $1",
    )
    .bind(topic_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn recalc_board_tx(tx: &mut Transaction<'_, Postgres>, board_id: i64) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE boards b
         SET topic_count = sub.t_cnt,
             post_count = sub.p_cnt,
             last_post_id = sub.l_pid
         FROM (
             SELECT
                 (SELECT COUNT(*)::int FROM topics WHERE board_id = $1 AND deleted_at IS NULL AND is_approved = TRUE) AS t_cnt,
                 (SELECT COUNT(*)::int FROM posts p JOIN topics t ON t.id = p.topic_id
                  WHERE p.board_id = $1 AND p.deleted_at IS NULL AND p.is_approved = TRUE
                    AND t.deleted_at IS NULL AND t.is_approved = TRUE) AS p_cnt,
                 (SELECT p.id FROM posts p JOIN topics t ON t.id = p.topic_id
                  WHERE p.board_id = $1 AND p.deleted_at IS NULL AND p.is_approved = TRUE
                    AND t.deleted_at IS NULL AND t.is_approved = TRUE
                  ORDER BY p.created_at DESC, p.id DESC LIMIT 1) AS l_pid
         ) sub
         WHERE b.id = $1",
    )
    .bind(board_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub struct ModRepo;

impl ModRepo {
    pub async fn set_topic_locked(
        pool: &PgPool,
        topic_id: TopicId,
        locked: bool,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE topics SET is_locked = $2, updated_at = NOW() WHERE id = $1")
            .bind(topic_id.0)
            .bind(locked)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn set_topic_sticky(
        pool: &PgPool,
        topic_id: TopicId,
        sticky: bool,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE topics SET is_sticky = $2, updated_at = NOW() WHERE id = $1")
            .bind(topic_id.0)
            .bind(sticky)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn move_topic(
        pool: &PgPool,
        topic_id: TopicId,
        dest_board_id: BoardId,
    ) -> Result<BoardId, DbError> {
        let mut tx = pool.begin().await?;
        let src_board_id: Option<i64> =
            sqlx::query_scalar("SELECT board_id FROM topics WHERE id = $1 FOR UPDATE")
                .bind(topic_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(src_bid) = src_board_id else {
            return Err(DbError::NotFound("Topic not found".to_string()));
        };
        let dest_exists: Option<i64> = sqlx::query_scalar("SELECT id FROM boards WHERE id = $1")
            .bind(dest_board_id.0)
            .fetch_optional(&mut *tx)
            .await?;
        if dest_exists.is_none() {
            return Err(DbError::NotFound("Destination board not found".to_string()));
        }

        sqlx::query("UPDATE topics SET board_id = $2, updated_at = NOW() WHERE id = $1")
            .bind(topic_id.0)
            .bind(dest_board_id.0)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE posts SET board_id = $2 WHERE topic_id = $1")
            .bind(topic_id.0)
            .bind(dest_board_id.0)
            .execute(&mut *tx)
            .await?;

        recalc_board_tx(&mut tx, src_bid).await?;
        if src_bid != dest_board_id.0 {
            recalc_board_tx(&mut tx, dest_board_id.0).await?;
        }
        tx.commit().await?;
        Ok(BoardId(src_bid))
    }

    pub async fn split_topic(
        pool: &PgPool,
        source_topic_id: TopicId,
        post_ids: &[i64],
        dest_board_id: BoardId,
        new_title: &str,
        new_slug: &str,
    ) -> Result<TopicId, DbError> {
        let title = new_title.trim();
        if title.is_empty() || post_ids.is_empty() {
            return Err(DbError::InvalidInput(
                "Split requires a new title and at least one post ID.".to_string(),
            ));
        }

        let mut tx = pool.begin().await?;
        let src_board_id: Option<i64> =
            sqlx::query_scalar("SELECT board_id FROM topics WHERE id = $1 FOR UPDATE")
                .bind(source_topic_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(src_bid) = src_board_id else {
            return Err(DbError::NotFound("Source topic not found".to_string()));
        };

        let selected: Vec<(i64, Option<i64>, String)> = sqlx::query_as(
            "SELECT id, author_id, author_name_snapshot
             FROM posts
             WHERE topic_id = $1 AND id = ANY($2) AND deleted_at IS NULL
             ORDER BY created_at ASC, id ASC",
        )
        .bind(source_topic_id.0)
        .bind(post_ids)
        .fetch_all(&mut *tx)
        .await?;
        if selected.is_empty() {
            return Err(DbError::InvalidInput(
                "No valid posts selected to split.".to_string(),
            ));
        }

        let remaining_cnt: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM posts
             WHERE topic_id = $1 AND deleted_at IS NULL AND NOT (id = ANY($2))",
        )
        .bind(source_topic_id.0)
        .bind(post_ids)
        .fetch_one(&mut *tx)
        .await?;
        if remaining_cnt == 0 {
            return Err(DbError::InvalidInput(
                "Cannot split all posts out of a topic; leave at least one post behind."
                    .to_string(),
            ));
        }

        let (_, first_author_id, first_author_name) = selected[0].clone();
        let new_topic_id: i64 = sqlx::query_scalar(
            "INSERT INTO topics (board_id, author_id, author_name_snapshot, title, slug, is_approved)
             VALUES ($1, $2, $3, $4, $5, TRUE)
             RETURNING id",
        )
        .bind(dest_board_id.0)
        .bind(first_author_id)
        .bind(&first_author_name)
        .bind(title)
        .bind(new_slug)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE posts SET topic_id = $2, board_id = $3 WHERE topic_id = $1 AND id = ANY($4)",
        )
        .bind(source_topic_id.0)
        .bind(new_topic_id)
        .bind(dest_board_id.0)
        .bind(post_ids)
        .execute(&mut *tx)
        .await?;

        recalc_topic_tx(&mut tx, source_topic_id.0).await?;
        recalc_topic_tx(&mut tx, new_topic_id).await?;
        recalc_board_tx(&mut tx, src_bid).await?;
        if dest_board_id.0 != src_bid {
            recalc_board_tx(&mut tx, dest_board_id.0).await?;
        }
        tx.commit().await?;
        Ok(TopicId(new_topic_id))
    }

    pub async fn merge_topics(
        pool: &PgPool,
        source_topic_id: TopicId,
        target_topic_id: TopicId,
    ) -> Result<(), DbError> {
        if source_topic_id == target_topic_id {
            return Err(DbError::InvalidInput(
                "Cannot merge a topic into itself.".to_string(),
            ));
        }
        let mut tx = pool.begin().await?;
        let src_board: Option<i64> =
            sqlx::query_scalar("SELECT board_id FROM topics WHERE id = $1 FOR UPDATE")
                .bind(source_topic_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let dst_board: Option<i64> =
            sqlx::query_scalar("SELECT board_id FROM topics WHERE id = $1 FOR UPDATE")
                .bind(target_topic_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let (Some(src_bid), Some(dst_bid)) = (src_board, dst_board) else {
            return Err(DbError::NotFound("Topic not found for merge".to_string()));
        };

        // Clear source topic post pointers before reparenting
        sqlx::query("UPDATE topics SET first_post_id = NULL, last_post_id = NULL WHERE id = $1")
            .bind(source_topic_id.0)
            .execute(&mut *tx)
            .await?;

        sqlx::query("UPDATE posts SET topic_id = $2, board_id = $3 WHERE topic_id = $1")
            .bind(source_topic_id.0)
            .bind(target_topic_id.0)
            .bind(dst_bid)
            .execute(&mut *tx)
            .await?;

        // Merge read states monotonically
        sqlx::query(
            "INSERT INTO topic_read_state (user_id, topic_id, last_read_post_id, is_unwatched, is_hidden)
             SELECT user_id, $2, last_read_post_id, is_unwatched, is_hidden
             FROM topic_read_state WHERE topic_id = $1
             ON CONFLICT (user_id, topic_id) DO UPDATE
             SET last_read_post_id = GREATEST(topic_read_state.last_read_post_id, EXCLUDED.last_read_post_id)",
        )
        .bind(source_topic_id.0)
        .bind(target_topic_id.0)
        .execute(&mut *tx)
        .await?;

        // Record permanent 301 redirect mapping and chain any existing redirects
        sqlx::query(
            "UPDATE legacy_id_map SET target_id = $2 WHERE source_kind = 'merged_topic' AND target_id = $1",
        )
        .bind(source_topic_id.0)
        .bind(target_topic_id.0)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO legacy_id_map (source_kind, legacy_id, target_id)
             VALUES ('merged_topic', $1, $2)
             ON CONFLICT (source_kind, legacy_id) DO UPDATE SET target_id = EXCLUDED.target_id",
        )
        .bind(source_topic_id.0)
        .bind(target_topic_id.0)
        .execute(&mut *tx)
        .await?;

        sqlx::query("DELETE FROM topics WHERE id = $1")
            .bind(source_topic_id.0)
            .execute(&mut *tx)
            .await?;

        recalc_topic_tx(&mut tx, target_topic_id.0).await?;
        recalc_board_tx(&mut tx, src_bid).await?;
        if dst_bid != src_bid {
            recalc_board_tx(&mut tx, dst_bid).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn lookup_merged_topic(
        pool: &PgPool,
        source_topic_id: TopicId,
    ) -> Result<Option<TopicId>, DbError> {
        let tid: Option<i64> = sqlx::query_scalar(
            "SELECT target_id FROM legacy_id_map WHERE source_kind = 'merged_topic' AND legacy_id = $1",
        )
        .bind(source_topic_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(tid.map(TopicId))
    }

    pub async fn soft_delete_topic(
        pool: &PgPool,
        topic_id: TopicId,
        actor_id: UserId,
        reason: &str,
        mode: DeletionMode,
    ) -> Result<Option<BoardId>, DbError> {
        let mut tx = pool.begin().await?;
        let src_bid: Option<i64> =
            sqlx::query_scalar("SELECT board_id FROM topics WHERE id = $1 FOR UPDATE")
                .bind(topic_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(src_bid) = src_bid else {
            return Err(DbError::NotFound("Topic not found".to_string()));
        };

        if mode == DeletionMode::RecycleBin {
            let bin_id: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM boards WHERE is_recycle_bin = TRUE ORDER BY id ASC LIMIT 1",
            )
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(recycle_bid) = bin_id
                && recycle_bid != src_bid
            {
                sqlx::query(
                    "UPDATE topics SET board_id = $2, delete_reason = $3, updated_at = NOW() WHERE id = $1",
                )
                .bind(topic_id.0)
                .bind(recycle_bid)
                .bind(reason)
                .execute(&mut *tx)
                .await?;
                sqlx::query("UPDATE posts SET board_id = $2 WHERE topic_id = $1")
                    .bind(topic_id.0)
                    .bind(recycle_bid)
                    .execute(&mut *tx)
                    .await?;
                recalc_board_tx(&mut tx, src_bid).await?;
                recalc_board_tx(&mut tx, recycle_bid).await?;
                tx.commit().await?;
                return Ok(Some(BoardId(recycle_bid)));
            }
        }

        sqlx::query(
            "UPDATE topics
             SET deleted_at = NOW(), deleted_by = $2, delete_reason = $3, updated_at = NOW()
             WHERE id = $1",
        )
        .bind(topic_id.0)
        .bind(actor_id.0)
        .bind(reason)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE posts
             SET deleted_at = COALESCE(deleted_at, NOW()), deleted_by = COALESCE(deleted_by, $2),
                 delete_reason = CASE WHEN delete_reason = '' THEN $3 ELSE delete_reason END
             WHERE topic_id = $1",
        )
        .bind(topic_id.0)
        .bind(actor_id.0)
        .bind(reason)
        .execute(&mut *tx)
        .await?;

        recalc_board_tx(&mut tx, src_bid).await?;
        tx.commit().await?;
        Ok(None)
    }

    pub async fn restore_topic(pool: &PgPool, topic_id: TopicId) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        let bid: Option<i64> =
            sqlx::query_scalar("SELECT board_id FROM topics WHERE id = $1 FOR UPDATE")
                .bind(topic_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(bid) = bid else {
            return Err(DbError::NotFound("Topic not found".to_string()));
        };
        sqlx::query(
            "UPDATE topics SET deleted_at = NULL, deleted_by = NULL, delete_reason = '', updated_at = NOW() WHERE id = $1",
        )
        .bind(topic_id.0)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE posts SET deleted_at = NULL, deleted_by = NULL, delete_reason = '' WHERE topic_id = $1",
        )
        .bind(topic_id.0)
        .execute(&mut *tx)
        .await?;
        recalc_topic_tx(&mut tx, topic_id.0).await?;
        recalc_board_tx(&mut tx, bid).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn hard_purge_topic(pool: &PgPool, topic_id: TopicId) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        let bid: Option<i64> =
            sqlx::query_scalar("SELECT board_id FROM topics WHERE id = $1 FOR UPDATE")
                .bind(topic_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(bid) = bid else {
            return Err(DbError::NotFound("Topic not found".to_string()));
        };
        sqlx::query(
            "UPDATE boards SET last_post_id = NULL
             WHERE last_post_id IN (SELECT id FROM posts WHERE topic_id = $1)",
        )
        .bind(topic_id.0)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE topics SET first_post_id = NULL, last_post_id = NULL WHERE id = $1")
            .bind(topic_id.0)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM topics WHERE id = $1")
            .bind(topic_id.0)
            .execute(&mut *tx)
            .await?;
        recalc_board_tx(&mut tx, bid).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn approve_topic(pool: &PgPool, topic_id: TopicId) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        let bid: Option<i64> =
            sqlx::query_scalar("SELECT board_id FROM topics WHERE id = $1 FOR UPDATE")
                .bind(topic_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(bid) = bid else {
            return Err(DbError::NotFound("Topic not found".to_string()));
        };
        sqlx::query("UPDATE topics SET is_approved = TRUE, updated_at = NOW() WHERE id = $1")
            .bind(topic_id.0)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE posts SET is_approved = TRUE WHERE topic_id = $1")
            .bind(topic_id.0)
            .execute(&mut *tx)
            .await?;
        recalc_topic_tx(&mut tx, topic_id.0).await?;
        recalc_board_tx(&mut tx, bid).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn soft_delete_post(
        pool: &PgPool,
        post_id: PostId,
        actor_id: UserId,
        reason: &str,
    ) -> Result<(TopicId, BoardId), DbError> {
        let mut tx = pool.begin().await?;
        let row: Option<(i64, i64)> =
            sqlx::query_as("SELECT topic_id, board_id FROM posts WHERE id = $1 FOR UPDATE")
                .bind(post_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((tid, bid)) = row else {
            return Err(DbError::NotFound("Post not found".to_string()));
        };
        sqlx::query(
            "UPDATE posts SET deleted_at = NOW(), deleted_by = $2, delete_reason = $3 WHERE id = $1",
        )
        .bind(post_id.0)
        .bind(actor_id.0)
        .bind(reason)
        .execute(&mut *tx)
        .await?;
        recalc_topic_tx(&mut tx, tid).await?;
        recalc_board_tx(&mut tx, bid).await?;
        tx.commit().await?;
        Ok((TopicId(tid), BoardId(bid)))
    }

    pub async fn restore_post(
        pool: &PgPool,
        post_id: PostId,
    ) -> Result<(TopicId, BoardId), DbError> {
        let mut tx = pool.begin().await?;
        let row: Option<(i64, i64)> =
            sqlx::query_as("SELECT topic_id, board_id FROM posts WHERE id = $1 FOR UPDATE")
                .bind(post_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((tid, bid)) = row else {
            return Err(DbError::NotFound("Post not found".to_string()));
        };
        sqlx::query(
            "UPDATE posts SET deleted_at = NULL, deleted_by = NULL, delete_reason = '' WHERE id = $1",
        )
        .bind(post_id.0)
        .execute(&mut *tx)
        .await?;
        recalc_topic_tx(&mut tx, tid).await?;
        recalc_board_tx(&mut tx, bid).await?;
        tx.commit().await?;
        Ok((TopicId(tid), BoardId(bid)))
    }

    pub async fn approve_post(
        pool: &PgPool,
        post_id: PostId,
    ) -> Result<(TopicId, BoardId), DbError> {
        let mut tx = pool.begin().await?;
        let row: Option<(i64, i64)> =
            sqlx::query_as("SELECT topic_id, board_id FROM posts WHERE id = $1 FOR UPDATE")
                .bind(post_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((tid, bid)) = row else {
            return Err(DbError::NotFound("Post not found".to_string()));
        };
        sqlx::query("UPDATE posts SET is_approved = TRUE WHERE id = $1")
            .bind(post_id.0)
            .execute(&mut *tx)
            .await?;
        recalc_topic_tx(&mut tx, tid).await?;
        recalc_board_tx(&mut tx, bid).await?;
        tx.commit().await?;
        Ok((TopicId(tid), BoardId(bid)))
    }

    pub async fn hard_purge_post(
        pool: &PgPool,
        post_id: PostId,
    ) -> Result<(TopicId, BoardId), DbError> {
        let mut tx = pool.begin().await?;
        let row: Option<(i64, i64)> =
            sqlx::query_as("SELECT topic_id, board_id FROM posts WHERE id = $1 FOR UPDATE")
                .bind(post_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((tid, bid)) = row else {
            return Err(DbError::NotFound("Post not found".to_string()));
        };
        sqlx::query("UPDATE boards SET last_post_id = NULL WHERE last_post_id = $1")
            .bind(post_id.0)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE topics
             SET first_post_id = CASE WHEN first_post_id = $1 THEN NULL ELSE first_post_id END,
                 last_post_id = CASE WHEN last_post_id = $1 THEN NULL ELSE last_post_id END
             WHERE id = $2",
        )
        .bind(post_id.0)
        .bind(tid)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM posts WHERE id = $1")
            .bind(post_id.0)
            .execute(&mut *tx)
            .await?;
        recalc_topic_tx(&mut tx, tid).await?;
        recalc_board_tx(&mut tx, bid).await?;
        tx.commit().await?;
        Ok((TopicId(tid), BoardId(bid)))
    }

    pub async fn list_topic_posts_for_mod(
        pool: &PgPool,
        topic_id: TopicId,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<PostWithAuthorRecord>, DbError> {
        let rows = sqlx::query_as::<_, PostWithAuthorRecord>(
            "SELECT p.id, p.topic_id, p.board_id, p.author_id, p.author_name_snapshot,
                    p.subject, p.body_raw, p.body_format, p.body_html_cache,
                    p.is_approved, p.deleted_at, p.edited_at, p.edit_reason, p.created_at,
                    COALESCE(u.custom_title, '') AS author_custom_title,
                    COALESCE(u.post_count, 0) AS author_post_count,
                    CASE WHEN COALESCE(u.hide_signatures, FALSE) THEN '' ELSE COALESCE(u.signature_html_cache, '') END AS author_signature_html,
                    (u.avatar_attachment_id IS NOT NULL) AS author_has_avatar,
                    u.created_at AS author_joined_at,
                    g.name AS author_group_name,
                    COALESCE(g.is_staff, FALSE) AS author_is_staff,
                    COALESCE(g.is_admin, FALSE) AS author_is_admin
             FROM posts p
             LEFT JOIN users u ON u.id = p.author_id
             LEFT JOIN groups g ON g.id = u.primary_group_id
             WHERE p.topic_id = $1
             ORDER BY p.created_at ASC, p.id ASC
             LIMIT $2 OFFSET $3",
        )
        .bind(topic_id.0)
        .bind(limit.clamp(1, 200))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn count_topic_posts_all(pool: &PgPool, topic_id: TopicId) -> Result<i64, DbError> {
        let cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM posts WHERE topic_id = $1")
            .bind(topic_id.0)
            .fetch_one(pool)
            .await?;
        Ok(cnt)
    }

    pub async fn list_topic_reply_bans(
        pool: &PgPool,
        topic_id: TopicId,
    ) -> Result<Vec<TopicReplyBanEntry>, DbError> {
        let rows = sqlx::query_as::<_, TopicReplyBanEntry>(
            "SELECT trb.topic_id, trb.user_id, u.username, u.display_name, trb.reason, trb.expires_at
             FROM topic_reply_bans trb
             JOIN users u ON u.id = trb.user_id
             WHERE trb.topic_id = $1
             ORDER BY trb.created_at DESC",
        )
        .bind(topic_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn add_topic_reply_ban(
        pool: &PgPool,
        topic_id: TopicId,
        target_user_id: UserId,
        actor_id: UserId,
        reason: &str,
        expires_at: Option<DateTime<Utc>>,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO topic_reply_bans (topic_id, user_id, reason, expires_at, created_by)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (topic_id, user_id) DO UPDATE
             SET reason = EXCLUDED.reason, expires_at = EXCLUDED.expires_at, created_by = EXCLUDED.created_by",
        )
        .bind(topic_id.0)
        .bind(target_user_id.0)
        .bind(reason.trim())
        .bind(expires_at)
        .bind(actor_id.0)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn remove_topic_reply_ban(
        pool: &PgPool,
        topic_id: TopicId,
        target_user_id: UserId,
    ) -> Result<(), DbError> {
        sqlx::query("DELETE FROM topic_reply_bans WHERE topic_id = $1 AND user_id = $2")
            .bind(topic_id.0)
            .bind(target_user_id.0)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn dashboard_counts(pool: &PgPool) -> Result<ModDashboardCounts, DbError> {
        let rec = sqlx::query_as::<_, ModDashboardCounts>(
            "SELECT
                (SELECT COUNT(*) FROM topics WHERE is_approved = FALSE AND deleted_at IS NULL) AS unapproved_topics,
                (SELECT COUNT(*) FROM posts WHERE is_approved = FALSE AND deleted_at IS NULL) AS unapproved_posts,
                (SELECT COUNT(*) FROM users WHERE status = 'pending_approval') AS pending_users,
                (SELECT COUNT(*) FROM reports WHERE status = 'open') AS open_reports,
                (SELECT COUNT(*) FROM bans WHERE expires_at IS NULL OR expires_at > NOW()) AS active_bans",
        )
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn list_unapproved_topics(
        pool: &PgPool,
    ) -> Result<Vec<UnapprovedTopicItem>, DbError> {
        let rows = sqlx::query_as::<_, UnapprovedTopicItem>(
            "SELECT t.id, t.board_id, b.name AS board_name, t.title, t.slug,
                    t.author_name_snapshot, t.created_at
             FROM topics t
             JOIN boards b ON b.id = t.board_id
             WHERE t.is_approved = FALSE AND t.deleted_at IS NULL
             ORDER BY t.created_at ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn list_unapproved_posts(pool: &PgPool) -> Result<Vec<UnapprovedPostItem>, DbError> {
        let rows = sqlx::query_as::<_, UnapprovedPostItem>(
            "SELECT p.id, p.topic_id, t.title AS topic_title, p.board_id, b.name AS board_name,
                    p.author_name_snapshot, p.body_raw, p.created_at
             FROM posts p
             JOIN topics t ON t.id = p.topic_id
             JOIN boards b ON b.id = p.board_id
             WHERE p.is_approved = FALSE AND p.deleted_at IS NULL AND t.is_approved = TRUE
             ORDER BY p.created_at ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn list_pending_users(pool: &PgPool) -> Result<Vec<PendingUserItem>, DbError> {
        let rows = sqlx::query_as::<_, PendingUserItem>(
            "SELECT id, username, display_name, email, created_at
             FROM users
             WHERE status = 'pending_approval'
             ORDER BY created_at ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn create_report(
        pool: &PgPool,
        target_type: &str,
        target_id: i64,
        board_id: Option<BoardId>,
        reporter_id: UserId,
        reason: &str,
    ) -> Result<i64, DbError> {
        let clean = reason.trim();
        if clean.is_empty() {
            return Err(DbError::InvalidInput(
                "Report reason cannot be empty.".to_string(),
            ));
        }
        let rid: i64 = sqlx::query_scalar(
            "INSERT INTO reports (target_type, target_id, board_id, reporter_id, reason)
             VALUES ($1, $2, $3, $4, $5)
             RETURNING id",
        )
        .bind(target_type)
        .bind(target_id)
        .bind(board_id.map(|b| b.0))
        .bind(reporter_id.0)
        .bind(clean)
        .fetch_one(pool)
        .await?;
        Ok(rid)
    }

    pub async fn list_reports(
        pool: &PgPool,
        status_filter: Option<&str>,
    ) -> Result<Vec<ReportSummaryRecord>, DbError> {
        let st = status_filter.map(str::trim).filter(|s| !s.is_empty());
        let rows = sqlx::query_as::<_, ReportSummaryRecord>(
            "SELECT r.id, r.target_type, r.target_id, r.board_id,
                    rep.display_name AS reporter_name,
                    r.reason, r.status,
                    res.display_name AS resolved_by_name,
                    r.resolved_at, r.created_at
             FROM reports r
             LEFT JOIN users rep ON rep.id = r.reporter_id
             LEFT JOIN users res ON res.id = r.resolved_by
             WHERE ($1::text IS NULL OR r.status = $1)
             ORDER BY (r.status = 'open') DESC, r.created_at DESC",
        )
        .bind(st)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_report(
        pool: &PgPool,
        report_id: i64,
    ) -> Result<Option<ReportSummaryRecord>, DbError> {
        let rec = sqlx::query_as::<_, ReportSummaryRecord>(
            "SELECT r.id, r.target_type, r.target_id, r.board_id,
                    rep.display_name AS reporter_name,
                    r.reason, r.status,
                    res.display_name AS resolved_by_name,
                    r.resolved_at, r.created_at
             FROM reports r
             LEFT JOIN users rep ON rep.id = r.reporter_id
             LEFT JOIN users res ON res.id = r.resolved_by
             WHERE r.id = $1",
        )
        .bind(report_id)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn list_report_comments(
        pool: &PgPool,
        report_id: i64,
    ) -> Result<Vec<ReportCommentRecord>, DbError> {
        let rows = sqlx::query_as::<_, ReportCommentRecord>(
            "SELECT rc.id, rc.report_id, rc.author_id, u.display_name AS author_name, rc.body, rc.created_at
             FROM report_comments rc
             LEFT JOIN users u ON u.id = rc.author_id
             WHERE rc.report_id = $1
             ORDER BY rc.created_at ASC, rc.id ASC",
        )
        .bind(report_id)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn add_report_comment(
        pool: &PgPool,
        report_id: i64,
        author_id: UserId,
        body: &str,
    ) -> Result<(), DbError> {
        let clean = body.trim();
        if clean.is_empty() {
            return Err(DbError::InvalidInput(
                "Comment cannot be empty.".to_string(),
            ));
        }
        sqlx::query("INSERT INTO report_comments (report_id, author_id, body) VALUES ($1, $2, $3)")
            .bind(report_id)
            .bind(author_id.0)
            .bind(clean)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn resolve_report(
        pool: &PgPool,
        report_id: i64,
        status: &str,
        actor_id: UserId,
    ) -> Result<(), DbError> {
        let st = match status {
            "resolved" | "dismissed" => status,
            _ => "open",
        };
        sqlx::query(
            "UPDATE reports
             SET status = $2,
                 resolved_by = CASE WHEN $2 = 'open' THEN NULL ELSE $3 END,
                 resolved_at = CASE WHEN $2 = 'open' THEN NULL ELSE NOW() END
             WHERE id = $1",
        )
        .bind(report_id)
        .bind(st)
        .bind(actor_id.0)
        .execute(pool)
        .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn issue_warning(
        pool: &PgPool,
        target_user_id: UserId,
        issuer_id: UserId,
        post_id: Option<PostId>,
        points: i16,
        reason: &str,
        staff_notes: &str,
        expires_at: Option<DateTime<Utc>>,
    ) -> Result<i64, DbError> {
        let clean = reason.trim();
        if clean.is_empty() {
            return Err(DbError::InvalidInput(
                "Warning reason cannot be empty.".to_string(),
            ));
        }
        let wid: i64 = sqlx::query_scalar(
            "INSERT INTO warnings (user_id, issuer_id, post_id, points, reason, staff_notes, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             RETURNING id",
        )
        .bind(target_user_id.0)
        .bind(issuer_id.0)
        .bind(post_id.map(|p| p.0))
        .bind(points.max(0))
        .bind(clean)
        .bind(staff_notes.trim())
        .bind(expires_at)
        .fetch_one(pool)
        .await?;
        Ok(wid)
    }

    pub async fn list_warnings(pool: &PgPool, limit: i64) -> Result<Vec<WarningRecord>, DbError> {
        let rows = sqlx::query_as::<_, WarningRecord>(
            "SELECT w.id, w.user_id, u.username, u.display_name, w.issuer_id,
                    iss.display_name AS issuer_name, w.post_id, w.points, w.reason,
                    w.staff_notes, w.expires_at, w.created_at
             FROM warnings w
             JOIN users u ON u.id = w.user_id
             LEFT JOIN users iss ON iss.id = w.issuer_id
             ORDER BY w.created_at DESC, w.id DESC
             LIMIT $1",
        )
        .bind(limit.clamp(1, 200))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_ban(
        pool: &PgPool,
        scope: &str,
        reason: &str,
        staff_notes: &str,
        expires_at: Option<DateTime<Utc>>,
        created_by: UserId,
        target_user_id: Option<UserId>,
        email_pattern: Option<&str>,
        ip_cidr: Option<IpNetwork>,
    ) -> Result<i64, DbError> {
        let valid_scope = match scope {
            "full" | "post_only" | "register_only" => scope,
            _ => {
                return Err(DbError::InvalidInput("Invalid ban scope.".to_string()));
            }
        };
        if target_user_id.is_none()
            && email_pattern.is_none_or(|s| s.trim().is_empty())
            && ip_cidr.is_none()
        {
            return Err(DbError::InvalidInput(
                "Provide at least one ban target (username, email pattern, or IP CIDR)."
                    .to_string(),
            ));
        }

        let mut tx = pool.begin().await?;
        let ban_id: i64 = sqlx::query_scalar(
            "INSERT INTO bans (scope, reason, staff_notes, expires_at, created_by)
             VALUES ($1, $2, $3, $4, $5)
             RETURNING id",
        )
        .bind(valid_scope)
        .bind(reason.trim())
        .bind(staff_notes.trim())
        .bind(expires_at)
        .bind(created_by.0)
        .fetch_one(&mut *tx)
        .await?;

        if let Some(uid) = target_user_id {
            sqlx::query(
                "INSERT INTO ban_rules (ban_id, rule_type, target_user_id)
                 VALUES ($1, 'user_id', $2)",
            )
            .bind(ban_id)
            .bind(uid.0)
            .execute(&mut *tx)
            .await?;

            // Immediate session revocation on full ban
            if valid_scope == "full" {
                sqlx::query("DELETE FROM sessions WHERE user_id = $1")
                    .bind(uid.0)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        if let Some(pat) = email_pattern.map(str::trim).filter(|s| !s.is_empty()) {
            sqlx::query(
                "INSERT INTO ban_rules (ban_id, rule_type, email_pattern)
                 VALUES ($1, 'email_pattern', $2)",
            )
            .bind(ban_id)
            .bind(pat)
            .execute(&mut *tx)
            .await?;
        }
        if let Some(cidr) = ip_cidr {
            sqlx::query(
                "INSERT INTO ban_rules (ban_id, rule_type, ip_cidr)
                 VALUES ($1, 'ip_cidr', $2)",
            )
            .bind(ban_id)
            .bind(cidr)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(ban_id)
    }

    pub async fn list_bans(pool: &PgPool) -> Result<Vec<BanRuleView>, DbError> {
        let rows = sqlx::query_as::<_, BanRuleView>(
            "SELECT COALESCE(br.id, 0) AS id, b.id AS ban_id, b.scope, b.reason, b.staff_notes,
                    b.expires_at, b.created_at, br.rule_type, br.target_user_id,
                    u.username AS target_username, br.email_pattern, br.ip_cidr
             FROM bans b
             LEFT JOIN ban_rules br ON br.ban_id = b.id
             LEFT JOIN users u ON u.id = br.target_user_id
             ORDER BY b.created_at DESC, b.id DESC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn delete_ban(pool: &PgPool, ban_id: i64) -> Result<(), DbError> {
        sqlx::query("DELETE FROM bans WHERE id = $1")
            .bind(ban_id)
            .execute(pool)
            .await?;
        Ok(())
    }
}
