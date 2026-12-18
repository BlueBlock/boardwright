//! PostgreSQL queries and mutations for the cutoff-safe 3-tier read-state engine (Spec #5).

use std::collections::{HashMap, HashSet};

use bw_core::types::{BoardId, PostId, TopicId, UserId};
use sqlx::{FromRow, PgPool};

use crate::error::DbError;
use crate::forum::TopicRecord;

#[derive(Debug, Clone, FromRow)]
pub struct FirstUnreadLocation {
    pub post_id: i64,
    pub page: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarkUnreadFromHereResult {
    pub preceding_post_id: i64,
    pub effective_floor: i64,
    pub clamped_by_cutoff: bool,
}

pub struct ReadStateRepo;

impl ReadStateRepo {
    /// Checks which accessible boards contain at least one unread topic for `(user_id, user_cutoff)`.
    /// Uses `idx_topics_board_last_post_id`.
    pub async fn board_unread_flags(
        pool: &PgPool,
        user_id: UserId,
        user_read_cutoff: PostId,
        allowed_board_ids: &[BoardId],
    ) -> Result<HashSet<BoardId>, DbError> {
        if allowed_board_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let ids: Vec<i64> = allowed_board_ids.iter().map(|b| b.0).collect();

        let rows: Vec<(i64, bool)> = sqlx::query_as(
            "SELECT b.id,
                    EXISTS (
                        SELECT 1
                        FROM topics t
                        LEFT JOIN topic_read_state trs
                               ON trs.topic_id = t.id AND trs.user_id = $1
                        LEFT JOIN board_read_state brs
                               ON brs.board_id = t.board_id AND brs.user_id = $1
                        WHERE t.board_id = b.id
                          AND t.deleted_at IS NULL
                          AND t.is_approved = TRUE
                          AND t.last_post_id IS NOT NULL
                          AND NOT COALESCE(trs.is_unwatched, FALSE)
                          AND t.last_post_id > GREATEST(
                              $2::bigint,
                              COALESCE(brs.mark_read_cutoff_post_id, 0),
                              COALESCE(trs.last_read_post_id, 0)
                          )
                    ) AS has_direct_unread
             FROM boards b
             WHERE b.id = ANY($3)",
        )
        .bind(user_id.0)
        .bind(user_read_cutoff.0.max(0))
        .bind(&ids)
        .fetch_all(pool)
        .await?;

        Ok(rows
            .into_iter()
            .filter_map(|(id, flag)| if flag { Some(BoardId(id)) } else { None })
            .collect())
    }

    /// Lists unread topics ordered by `last_post_at DESC, id DESC`.
    pub async fn unread_topics(
        pool: &PgPool,
        user_id: UserId,
        user_read_cutoff: PostId,
        allowed_board_ids: &[BoardId],
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TopicRecord>, DbError> {
        if allowed_board_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = allowed_board_ids.iter().map(|b| b.0).collect();

        let rows = sqlx::query_as::<_, TopicRecord>(
            "SELECT t.id, t.board_id, t.prefix_id, t.author_id, t.author_name_snapshot,
                    t.title, t.slug, t.is_sticky, t.is_locked, t.is_approved,
                    t.view_count, t.reply_count, t.first_post_id, t.last_post_id,
                    t.last_post_at, t.poll_id, t.deleted_at, t.created_at
             FROM topics t
             LEFT JOIN topic_read_state trs
                    ON trs.topic_id = t.id AND trs.user_id = $1
             LEFT JOIN board_read_state brs
                    ON brs.board_id = t.board_id AND brs.user_id = $1
             WHERE t.board_id = ANY($3)
               AND t.deleted_at IS NULL
               AND t.is_approved = TRUE
               AND t.last_post_id IS NOT NULL
               AND NOT COALESCE(trs.is_unwatched, FALSE)
               AND t.last_post_id > GREATEST(
                   $2::bigint,
                   COALESCE(brs.mark_read_cutoff_post_id, 0),
                   COALESCE(trs.last_read_post_id, 0)
               )
             ORDER BY t.last_post_at DESC, t.id DESC
             LIMIT $4 OFFSET $5",
        )
        .bind(user_id.0)
        .bind(user_read_cutoff.0.max(0))
        .bind(&ids)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;

        Ok(rows)
    }

    /// Returns the unread topic count capped at `100` for `#bw-nav-unread`.
    pub async fn unread_badge_count(
        pool: &PgPool,
        user_id: UserId,
        user_read_cutoff: PostId,
        allowed_board_ids: &[BoardId],
    ) -> Result<i64, DbError> {
        if allowed_board_ids.is_empty() {
            return Ok(0);
        }
        let ids: Vec<i64> = allowed_board_ids.iter().map(|b| b.0).collect();

        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM (
                 SELECT 1
                 FROM topics t
                 LEFT JOIN topic_read_state trs
                        ON trs.topic_id = t.id AND trs.user_id = $1
                 LEFT JOIN board_read_state brs
                        ON brs.board_id = t.board_id AND brs.user_id = $1
                 WHERE t.board_id = ANY($3)
                   AND t.deleted_at IS NULL
                   AND t.is_approved = TRUE
                   AND t.last_post_id IS NOT NULL
                   AND NOT COALESCE(trs.is_unwatched, FALSE)
                   AND t.last_post_id > GREATEST(
                       $2::bigint,
                       COALESCE(brs.mark_read_cutoff_post_id, 0),
                       COALESCE(trs.last_read_post_id, 0)
                   )
                 LIMIT 100
             ) sub",
        )
        .bind(user_id.0)
        .bind(user_read_cutoff.0.max(0))
        .bind(&ids)
        .fetch_one(pool)
        .await?;

        Ok(count)
    }

    /// Computes effective read cutoff for `(user_id, board_id, topic_id)`.
    pub async fn effective_cutoff(
        pool: &PgPool,
        user_id: UserId,
        board_id: BoardId,
        topic_id: TopicId,
    ) -> Result<PostId, DbError> {
        let cutoff: i64 = sqlx::query_scalar(
            "SELECT GREATEST(
                 u.read_cutoff_post_id,
                 COALESCE((SELECT mark_read_cutoff_post_id FROM board_read_state WHERE user_id = $1 AND board_id = $2), 0),
                 COALESCE((SELECT last_read_post_id FROM topic_read_state WHERE user_id = $1 AND topic_id = $3), 0)
             )
             FROM users u
             WHERE u.id = $1",
        )
        .bind(user_id.0)
        .bind(board_id.0)
        .bind(topic_id.0)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("user {}", user_id.0)))?;

        Ok(PostId(cutoff))
    }

    /// Finds the first unread visible post in a topic and its exact 1-based page number
    /// (accounting for soft-deleted and unapproved posts before it).
    pub async fn first_unread_post_location(
        pool: &PgPool,
        user_id: UserId,
        topic_id: TopicId,
        posts_per_page: i32,
    ) -> Result<Option<FirstUnreadLocation>, DbError> {
        let board_id: Option<i64> = sqlx::query_scalar(
            "SELECT board_id FROM topics WHERE id = $1 AND deleted_at IS NULL AND is_approved = TRUE",
        )
        .bind(topic_id.0)
        .fetch_optional(pool)
        .await?;

        let Some(board_id) = board_id else {
            return Ok(None);
        };

        let cutoff = Self::effective_cutoff(pool, user_id, BoardId(board_id), topic_id).await?;
        let per_page = i64::from(posts_per_page.max(1));

        let first_unread: Option<(i64, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
            "SELECT id, created_at
             FROM posts
             WHERE topic_id = $1
               AND deleted_at IS NULL
               AND is_approved = TRUE
               AND id > $2
             ORDER BY created_at ASC, id ASC
             LIMIT 1",
        )
        .bind(topic_id.0)
        .bind(cutoff.0)
        .fetch_optional(pool)
        .await?;

        let Some((post_id, created_at)) = first_unread else {
            return Ok(None);
        };

        let preceding_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)
             FROM posts
             WHERE topic_id = $1
               AND deleted_at IS NULL
               AND is_approved = TRUE
               AND (created_at, id) < ($2, $3)",
        )
        .bind(topic_id.0)
        .bind(created_at)
        .bind(post_id)
        .fetch_one(pool)
        .await?;

        let page = (preceding_count / per_page) + 1;
        Ok(Some(FirstUnreadLocation { post_id, page }))
    }

    /// Monotonically advances a user's per-topic read pointer after viewing a topic page.
    pub async fn advance_topic_read(
        pool: &PgPool,
        user_id: UserId,
        topic_id: TopicId,
        page_max_post_id: PostId,
    ) -> Result<(), DbError> {
        if page_max_post_id.0 <= 0 {
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO topic_read_state (user_id, topic_id, last_read_post_id, updated_at)
             VALUES ($1, $2, $3, NOW())
             ON CONFLICT (user_id, topic_id) DO UPDATE
             SET last_read_post_id = GREATEST(topic_read_state.last_read_post_id, EXCLUDED.last_read_post_id),
                 updated_at = NOW()",
        )
        .bind(user_id.0)
        .bind(topic_id.0)
        .bind(page_max_post_id.0)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Global "Mark All Read" with negative check & server-side future-cutoff clamping.
    pub async fn mark_all_read(
        pool: &PgPool,
        user_id: UserId,
        submitted_cutoff: PostId,
    ) -> Result<PostId, DbError> {
        if submitted_cutoff.0 < 0 {
            return Err(DbError::InvalidInput(
                "cutoff_post_id must be non-negative".to_string(),
            ));
        }

        let updated_cutoff: i64 = sqlx::query_scalar(
            "WITH max_vis AS (
                 SELECT COALESCE(MAX(id), 0) AS max_id
                 FROM posts
                 WHERE deleted_at IS NULL AND is_approved = TRUE
             )
             UPDATE users
             SET read_cutoff_post_id = GREATEST(
                     read_cutoff_post_id,
                     LEAST($2::bigint, max_vis.max_id)
                 ),
                 updated_at = NOW()
             FROM max_vis
             WHERE users.id = $1
             RETURNING users.read_cutoff_post_id",
        )
        .bind(user_id.0)
        .bind(submitted_cutoff.0)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("user {}", user_id.0)))?;

        Ok(PostId(updated_cutoff))
    }

    /// Per-board "Mark Board Read" with server-side future-cutoff clamping.
    pub async fn mark_boards_read(
        pool: &PgPool,
        user_id: UserId,
        board_ids: &[BoardId],
        submitted_cutoff: PostId,
    ) -> Result<(), DbError> {
        if submitted_cutoff.0 < 0 {
            return Err(DbError::InvalidInput(
                "cutoff_post_id must be non-negative".to_string(),
            ));
        }
        if board_ids.is_empty() {
            return Ok(());
        }
        let ids: Vec<i64> = board_ids.iter().map(|b| b.0).collect();

        sqlx::query(
            "WITH max_vis AS (
                 SELECT COALESCE(MAX(id), 0) AS max_id
                 FROM posts
                 WHERE deleted_at IS NULL AND is_approved = TRUE
             )
             INSERT INTO board_read_state (user_id, board_id, mark_read_cutoff_post_id, marked_read_at)
             SELECT $1, b_id, LEAST($3::bigint, max_vis.max_id), NOW()
             FROM UNNEST($2::bigint[]) AS b_id
             CROSS JOIN max_vis
             ON CONFLICT (user_id, board_id) DO UPDATE
             SET mark_read_cutoff_post_id = GREATEST(
                     board_read_state.mark_read_cutoff_post_id,
                     EXCLUDED.mark_read_cutoff_post_id
                 ),
                 marked_read_at = NOW()",
        )
        .bind(user_id.0)
        .bind(&ids)
        .bind(submitted_cutoff.0)
        .execute(pool)
        .await?;

        Ok(())
    }

    /// Batch "Mark Topics Read" with server-side future-cutoff clamping.
    pub async fn mark_topics_read(
        pool: &PgPool,
        user_id: UserId,
        items: &[(TopicId, PostId)],
    ) -> Result<(), DbError> {
        if items.is_empty() {
            return Ok(());
        }
        let mut topic_ids = Vec::with_capacity(items.len());
        let mut cutoffs = Vec::with_capacity(items.len());
        for (tid, cutoff) in items {
            if cutoff.0 < 0 {
                return Err(DbError::InvalidInput(
                    "cutoff_post_id must be non-negative".to_string(),
                ));
            }
            topic_ids.push(tid.0);
            cutoffs.push(cutoff.0);
        }

        sqlx::query(
            "WITH max_vis AS (
                 SELECT COALESCE(MAX(id), 0) AS max_id
                 FROM posts
                 WHERE deleted_at IS NULL AND is_approved = TRUE
             )
             INSERT INTO topic_read_state (user_id, topic_id, last_read_post_id, updated_at)
             SELECT $1, v.tid, LEAST(v.cutoff, max_vis.max_id), NOW()
             FROM UNNEST($2::bigint[], $3::bigint[]) AS v(tid, cutoff)
             CROSS JOIN max_vis
             ON CONFLICT (user_id, topic_id) DO UPDATE
             SET last_read_post_id = GREATEST(
                     topic_read_state.last_read_post_id,
                     EXCLUDED.last_read_post_id
                 ),
                 updated_at = NOW()",
        )
        .bind(user_id.0)
        .bind(&topic_ids)
        .bind(&cutoffs)
        .execute(pool)
        .await?;

        Ok(())
    }

    /// Toggles `is_unwatched` and `is_hidden` on a topic without losing reading progress.
    pub async fn set_topic_unwatched(
        pool: &PgPool,
        user_id: UserId,
        topic_id: TopicId,
        is_unwatched: bool,
        is_hidden: bool,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO topic_read_state (user_id, topic_id, last_read_post_id, is_unwatched, is_hidden, updated_at)
             VALUES ($1, $2, 0, $3, $4, NOW())
             ON CONFLICT (user_id, topic_id) DO UPDATE
             SET is_unwatched = EXCLUDED.is_unwatched,
                 is_hidden = EXCLUDED.is_hidden,
                 updated_at = NOW()",
        )
        .bind(user_id.0)
        .bind(topic_id.0)
        .bind(is_unwatched)
        .bind(is_hidden)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Lists participated or watched unread topics (Spec #5 Section 2.5).
    pub async fn unread_replies_topics(
        pool: &PgPool,
        user_id: UserId,
        user_read_cutoff: PostId,
        allowed_board_ids: &[BoardId],
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TopicRecord>, DbError> {
        if allowed_board_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = allowed_board_ids.iter().map(|b| b.0).collect();

        let rows = sqlx::query_as::<_, TopicRecord>(
            "SELECT t.id, t.board_id, t.prefix_id, t.author_id, t.author_name_snapshot,
                    t.title, t.slug, t.is_sticky, t.is_locked, t.is_approved,
                    t.view_count, t.reply_count, t.first_post_id, t.last_post_id,
                    t.last_post_at, t.poll_id, t.deleted_at, t.created_at
             FROM topics t
             LEFT JOIN topic_read_state trs
                    ON trs.topic_id = t.id AND trs.user_id = $1
             LEFT JOIN board_read_state brs
                    ON brs.board_id = t.board_id AND brs.user_id = $1
             WHERE t.board_id = ANY($3)
               AND t.deleted_at IS NULL
               AND t.is_approved = TRUE
               AND t.last_post_id IS NOT NULL
               AND NOT COALESCE(trs.is_unwatched, FALSE)
               AND t.last_post_id > GREATEST(
                   $2::bigint,
                   COALESCE(brs.mark_read_cutoff_post_id, 0),
                   COALESCE(trs.last_read_post_id, 0)
               )
               AND (
                   EXISTS (
                       SELECT 1 FROM posts p
                       WHERE p.topic_id = t.id
                         AND p.author_id = $1
                         AND p.deleted_at IS NULL
                         AND p.is_approved = TRUE
                   )
                   OR EXISTS (
                       SELECT 1 FROM topic_subscriptions ts
                       WHERE ts.topic_id = t.id AND ts.user_id = $1
                   )
               )
             ORDER BY t.last_post_at DESC, t.id DESC
             LIMIT $4 OFFSET $5",
        )
        .bind(user_id.0)
        .bind(user_read_cutoff.0.max(0))
        .bind(&ids)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;

        Ok(rows)
    }

    pub async fn get_board_cutoff(
        pool: &PgPool,
        user_id: UserId,
        board_id: BoardId,
    ) -> Result<Option<PostId>, DbError> {
        let val: Option<i64> = sqlx::query_scalar(
            "SELECT mark_read_cutoff_post_id FROM board_read_state WHERE user_id = $1 AND board_id = $2",
        )
        .bind(user_id.0)
        .bind(board_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(val.map(PostId))
    }

    pub async fn list_topic_read_map(
        pool: &PgPool,
        user_id: UserId,
        topic_ids: &[TopicId],
    ) -> Result<HashMap<TopicId, (PostId, bool)>, DbError> {
        if topic_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids: Vec<i64> = topic_ids.iter().map(|t| t.0).collect();
        let rows: Vec<(i64, i64, bool)> = sqlx::query_as(
            "SELECT topic_id, last_read_post_id, is_unwatched
             FROM topic_read_state
             WHERE user_id = $1 AND topic_id = ANY($2)",
        )
        .bind(user_id.0)
        .bind(&ids)
        .fetch_all(pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|(tid, lrp, unw)| (TopicId(tid), (PostId(lrp), unw)))
            .collect())
    }

    /// Batched per-topic unread visible post counts (capped at 100 for `99+` display).
    /// Zero N+1 queries across board_view and /unread listings.
    pub async fn topic_unread_counts(
        pool: &PgPool,
        user_id: UserId,
        user_read_cutoff: PostId,
        topic_ids: &[TopicId],
    ) -> Result<HashMap<TopicId, i64>, DbError> {
        if topic_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids: Vec<i64> = topic_ids.iter().map(|t| t.0).collect();
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT t.id,
                    LEAST(COUNT(p.id), 100)::bigint AS unread_count
             FROM topics t
             LEFT JOIN topic_read_state trs
                    ON trs.topic_id = t.id AND trs.user_id = $1
             LEFT JOIN board_read_state brs
                    ON brs.board_id = t.board_id AND brs.user_id = $1
             JOIN posts p
               ON p.topic_id = t.id
              AND p.deleted_at IS NULL
              AND p.is_approved = TRUE
              AND p.id > GREATEST(
                    $2::bigint,
                    COALESCE(brs.mark_read_cutoff_post_id, 0),
                    COALESCE(trs.last_read_post_id, 0)
                  )
             WHERE t.id = ANY($3)
               AND t.deleted_at IS NULL
               AND t.is_approved = TRUE
               AND NOT COALESCE(trs.is_unwatched, FALSE)
             GROUP BY t.id",
        )
        .bind(user_id.0)
        .bind(user_read_cutoff.0.max(0))
        .bind(&ids)
        .fetch_all(pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|(tid, cnt)| (TopicId(tid), cnt))
            .collect())
    }

    /// Deliberate user-initiated "Mark unread from here" action (`BP-025`).
    /// Sets `topic_read_state.last_read_post_id` to the immediately preceding visible post ID
    /// (bypassing monotonic `GREATEST` strictly for this explicit user action), while reporting
    /// whether a newer global (`users.read_cutoff_post_id`) or board (`board_read_state`) cutoff
    /// supersedes `target_post_id` without corrupting other topics' cutoffs.
    pub async fn mark_topic_unread_from_post(
        pool: &PgPool,
        user_id: UserId,
        board_id: BoardId,
        topic_id: TopicId,
        target_post_id: PostId,
    ) -> Result<MarkUnreadFromHereResult, DbError> {
        let preceding_post_id: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(id), 0)
             FROM posts
             WHERE topic_id = $1
               AND deleted_at IS NULL
               AND is_approved = TRUE
               AND id < $2",
        )
        .bind(topic_id.0)
        .bind(target_post_id.0)
        .fetch_one(pool)
        .await?;

        let effective_floor: i64 = sqlx::query_scalar(
            "SELECT GREATEST(
                 u.read_cutoff_post_id,
                 COALESCE((SELECT mark_read_cutoff_post_id FROM board_read_state WHERE user_id = $1 AND board_id = $2), 0)
             )
             FROM users u
             WHERE u.id = $1",
        )
        .bind(user_id.0)
        .bind(board_id.0)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("user {}", user_id.0)))?;

        sqlx::query(
            "INSERT INTO topic_read_state (user_id, topic_id, last_read_post_id, is_unwatched, updated_at)
             VALUES ($1, $2, $3, FALSE, NOW())
             ON CONFLICT (user_id, topic_id) DO UPDATE
             SET last_read_post_id = EXCLUDED.last_read_post_id,
                 is_unwatched = FALSE,
                 updated_at = NOW()",
        )
        .bind(user_id.0)
        .bind(topic_id.0)
        .bind(preceding_post_id)
        .execute(pool)
        .await?;

        Ok(MarkUnreadFromHereResult {
            preceding_post_id,
            effective_floor,
            clamped_by_cutoff: effective_floor >= target_post_id.0,
        })
    }
}
