//! Phase 8 (`v1.4`) repositories:
//! - Structured power-user PostgreSQL FTS search (`author:`, `board:`, `tag:`, `is:solved`,
//!   `has:attachment`, `in:title`, `after:`, `before:`)
//! - Saved Searches (`saved_searches`)
//! - Global & per-board scheduled Announcements (`announcements`)
//! - Per-board Topic Templates (`boards.topic_template`)
//! - Scheduled Topic Auto-Lock (`topics.auto_lock_at`)

use bw_core::search::{ParsedSearchQuery, SearchSort};
use bw_core::types::{BoardId, TopicId, UserId};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;
use crate::forum::SearchHitRecord;

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct SavedSearchRecord {
    pub id: i64,
    pub user_id: i64,
    pub label: String,
    pub query_text: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct AnnouncementRecord {
    pub id: i64,
    pub board_id: Option<i64>,
    pub title: String,
    pub body_html: String,
    pub variant: String,
    pub is_active: bool,
    pub starts_at: Option<DateTime<Utc>>,
    pub ends_at: Option<DateTime<Utc>>,
    pub created_by: Option<i64>,
    pub created_at: DateTime<Utc>,
}

pub struct SavedSearchRepo;

impl SavedSearchRepo {
    pub async fn list_for_user(
        pool: &PgPool,
        user_id: UserId,
    ) -> Result<Vec<SavedSearchRecord>, DbError> {
        let rows = sqlx::query_as::<_, SavedSearchRecord>(
            "SELECT id, user_id, label, query_text, created_at
             FROM saved_searches
             WHERE user_id = $1
             ORDER BY created_at DESC
             LIMIT 25",
        )
        .bind(user_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn create(
        pool: &PgPool,
        user_id: UserId,
        label: &str,
        query_text: &str,
    ) -> Result<SavedSearchRecord, DbError> {
        let clean_label: String = label.trim().chars().take(80).collect();
        let clean_q: String = query_text.trim().chars().take(300).collect();
        if clean_label.is_empty() || clean_q.is_empty() {
            return Err(DbError::InvalidInput(
                "Saved search label and query are required.".to_string(),
            ));
        }
        let rec = sqlx::query_as::<_, SavedSearchRecord>(
            "INSERT INTO saved_searches (user_id, label, query_text)
             VALUES ($1, $2, $3)
             RETURNING id, user_id, label, query_text, created_at",
        )
        .bind(user_id.0)
        .bind(&clean_label)
        .bind(&clean_q)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn delete(pool: &PgPool, id: i64, owner: UserId) -> Result<u64, DbError> {
        let res = sqlx::query("DELETE FROM saved_searches WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(owner.0)
            .execute(pool)
            .await?;
        Ok(res.rows_affected())
    }
}

pub struct AnnouncementRepo;

impl AnnouncementRepo {
    pub async fn list_active_for_scope(
        pool: &PgPool,
        board_id: Option<BoardId>,
    ) -> Result<Vec<AnnouncementRecord>, DbError> {
        let mut rows = sqlx::query_as::<_, AnnouncementRecord>(
            "SELECT id, board_id, title, body_html, variant, is_active, starts_at, ends_at, created_by, created_at
             FROM announcements
             WHERE is_active = TRUE
               AND (starts_at IS NULL OR starts_at <= NOW())
               AND (ends_at IS NULL OR ends_at >= NOW())
               AND (board_id IS NULL OR ($1::bigint IS NOT NULL AND board_id = $1))
             ORDER BY board_id NULLS FIRST, created_at DESC
             LIMIT 10",
        )
        .bind(board_id.map(|b| b.0))
        .fetch_all(pool)
        .await?;
        let ver = concat!("v", env!("CARGO_PKG_VERSION"));
        for row in &mut rows {
            if row.body_html.contains("{{version}}") {
                row.body_html = row.body_html.replace("{{version}}", ver);
            }
            if row.title.contains("{{version}}") {
                row.title = row.title.replace("{{version}}", ver);
            }
        }
        Ok(rows)
    }

    pub async fn list_all(pool: &PgPool) -> Result<Vec<AnnouncementRecord>, DbError> {
        let rows = sqlx::query_as::<_, AnnouncementRecord>(
            "SELECT id, board_id, title, body_html, variant, is_active, starts_at, ends_at, created_by, created_at
             FROM announcements
             ORDER BY created_at DESC
             LIMIT 100",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create(
        pool: &PgPool,
        board_id: Option<BoardId>,
        title: &str,
        body_html: &str,
        variant: &str,
        starts_at: Option<DateTime<Utc>>,
        ends_at: Option<DateTime<Utc>>,
        created_by: Option<UserId>,
    ) -> Result<AnnouncementRecord, DbError> {
        let clean_title: String = title.trim().chars().take(160).collect();
        if clean_title.is_empty() || body_html.trim().is_empty() {
            return Err(DbError::InvalidInput(
                "Announcement title and body are required.".to_string(),
            ));
        }
        let clean_variant = match variant {
            "warning" | "success" => variant,
            _ => "info",
        };
        let rec = sqlx::query_as::<_, AnnouncementRecord>(
            "INSERT INTO announcements (board_id, title, body_html, variant, is_active, starts_at, ends_at, created_by)
             VALUES ($1, $2, $3, $4, TRUE, $5, $6, $7)
             RETURNING id, board_id, title, body_html, variant, is_active, starts_at, ends_at, created_by, created_at",
        )
        .bind(board_id.map(|b| b.0))
        .bind(&clean_title)
        .bind(body_html)
        .bind(clean_variant)
        .bind(starts_at)
        .bind(ends_at)
        .bind(created_by.map(|u| u.0))
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn toggle_active(pool: &PgPool, id: i64) -> Result<(), DbError> {
        sqlx::query("UPDATE announcements SET is_active = NOT is_active WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn delete(pool: &PgPool, id: i64) -> Result<(), DbError> {
        sqlx::query("DELETE FROM announcements WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(())
    }
}

pub struct BoardTemplateRepo;

impl BoardTemplateRepo {
    pub async fn get_template(pool: &PgPool, board_id: BoardId) -> Result<String, DbError> {
        let tpl: Option<String> =
            sqlx::query_scalar("SELECT topic_template FROM boards WHERE id = $1")
                .bind(board_id.0)
                .fetch_optional(pool)
                .await?;
        Ok(tpl.unwrap_or_default())
    }

    pub async fn set_template(
        pool: &PgPool,
        board_id: BoardId,
        template: &str,
    ) -> Result<(), DbError> {
        let clean: String = template.chars().take(8000).collect();
        sqlx::query("UPDATE boards SET topic_template = $2 WHERE id = $1")
            .bind(board_id.0)
            .bind(&clean)
            .execute(pool)
            .await?;
        Ok(())
    }
}

pub struct AutoLockRepo;

impl AutoLockRepo {
    pub async fn set_auto_lock(
        pool: &PgPool,
        topic_id: TopicId,
        auto_lock_at: Option<DateTime<Utc>>,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE topics SET auto_lock_at = $2 WHERE id = $1")
            .bind(topic_id.0)
            .bind(auto_lock_at)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Locks any unlocked topics whose `auto_lock_at <= NOW()`. Returns number of locked topics.
    pub async fn lock_due_topics(pool: &PgPool) -> Result<u64, DbError> {
        let res = sqlx::query(
            "UPDATE topics
             SET is_locked = TRUE, auto_lock_at = NULL
             WHERE auto_lock_at IS NOT NULL
               AND auto_lock_at <= NOW()
               AND is_locked = FALSE
               AND deleted_at IS NULL",
        )
        .execute(pool)
        .await?;
        Ok(res.rows_affected())
    }
}

pub struct AdvancedSearchRepo;

impl AdvancedSearchRepo {
    /// Permission-filtered structured PostgreSQL search supporting `author:`, `board:`, `tag:`,
    /// `is:solved`, `has:attachment`, `in:title`, `after:`, `before:`, plus FTS ranking.
    pub async fn search_posts_structured(
        pool: &PgPool,
        allowed_boards: &[BoardId],
        q: &ParsedSearchQuery,
        ts_config: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<SearchHitRecord>, DbError> {
        if allowed_boards.is_empty() || !q.has_any_criteria() {
            return Ok(Vec::new());
        }
        let bids: Vec<i64> = allowed_boards.iter().map(|b| b.0).collect();
        let regconfig = match ts_config {
            "simple" | "english" | "german" | "french" | "spanish" => ts_config,
            _ => "english",
        };
        let has_text = !q.text_terms.trim().is_empty();
        let text_q = q.text_terms.trim();

        let order_sql = match q.sort {
            SearchSort::Newest => "p.created_at DESC, p.id DESC",
            SearchSort::Oldest => "p.created_at ASC, p.id ASC",
            SearchSort::Relevance => "rank DESC, p.created_at DESC, p.id DESC",
        };
        let sql = format!(
            "SELECT
                p.id AS post_id,
                p.topic_id,
                p.board_id,
                p.author_id,
                p.author_name_snapshot,
                t.title AS topic_title,
                t.slug AS topic_slug,
                p.subject,
                CASE
                    WHEN $3 THEN ts_headline($2::regconfig, left(p.body_raw, 1200), websearch_to_tsquery($2::regconfig, $4), 'MaxWords=32, MinWords=12')
                    ELSE left(p.body_raw, 220)
                END AS snippet,
                CASE
                    WHEN $3 THEN ts_rank(p.search_tsv, websearch_to_tsquery($2::regconfig, $4))::real
                    ELSE 1.0::real
                END AS rank,
                p.created_at
             FROM posts p
             JOIN topics t ON t.id = p.topic_id
             JOIN boards b ON b.id = p.board_id
             LEFT JOIN users u ON u.id = p.author_id
             WHERE p.board_id = ANY($1)
               AND p.is_approved = TRUE
               AND p.deleted_at IS NULL
               AND t.is_approved = TRUE
               AND t.deleted_at IS NULL
               AND (
                    NOT $3
                    OR (NOT $10 AND p.search_tsv @@ websearch_to_tsquery($2::regconfig, $4))
                    OR ($10 AND to_tsvector($2::regconfig, t.title) @@ websearch_to_tsquery($2::regconfig, $4))
               )
               AND ($5::text IS NULL OR lower(u.username) = $5 OR lower(p.author_name_snapshot) = $5)
               AND ($6::text IS NULL OR lower(b.slug) = $6)
               AND (
                    $7::text IS NULL
                    OR EXISTS (
                        SELECT 1
                        FROM topic_tag_links ttl
                        JOIN topic_tags tg ON tg.id = ttl.tag_id
                        WHERE ttl.topic_id = t.id AND tg.slug = $7
                    )
               )
               AND (NOT $8 OR t.solution_post_id IS NOT NULL)
               AND (
                    NOT $9
                    OR EXISTS (SELECT 1 FROM attachments a WHERE a.post_id = p.id)
               )
               AND ($11::timestamptz IS NULL OR p.created_at >= $11)
               AND ($12::timestamptz IS NULL OR p.created_at <= $12)
               AND ($15::smallint IS NULL OR (t.rating_count > 0 AND t.rating_avg >= $15::real))
             ORDER BY {order_sql}
             LIMIT $13 OFFSET $14"
        );
        let rows = sqlx::query_as::<_, SearchHitRecord>(sqlx::AssertSqlSafe(sql))
            .bind(&bids)
            .bind(regconfig)
            .bind(has_text)
            .bind(text_q)
            .bind(q.author.as_deref())
            .bind(q.board_slug.as_deref())
            .bind(q.tag_slug.as_deref())
            .bind(q.only_solved)
            .bind(q.has_attachment)
            .bind(q.in_title_only)
            .bind(q.after)
            .bind(q.before)
            .bind(limit)
            .bind(offset)
            .bind(q.min_rating.map(i16::from))
            .fetch_all(pool)
            .await?;
        Ok(rows)
    }
}
