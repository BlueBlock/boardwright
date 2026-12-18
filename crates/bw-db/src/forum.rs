//! PostgreSQL repositories for categories, boards, topics, posts, FTS, and counter invariants.

use std::collections::{HashMap, HashSet};

use bw_bbcode::{RenderContext, render_bbcode, render_markdown};
use bw_core::types::{BoardId, BodyFormat, CategoryId, PostId, TopicId, UserId};
use chrono::{DateTime, Utc};
use sqlx::types::ipnetwork::IpNetwork;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;

#[derive(Debug, Clone, FromRow)]
pub struct CategoryRecord {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub sort_order: i32,
    pub is_collapsed_default: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct BoardRecord {
    pub id: i64,
    pub category_id: i64,
    pub parent_board_id: Option<i64>,
    pub permission_profile_id: i64,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub sort_order: i32,
    pub count_posts: bool,
    pub require_prefix: bool,
    pub is_recycle_bin: bool,
    pub redirect_url: Option<String>,
    pub override_theme_id: Option<String>,
    pub lock_override_theme: bool,
    pub topic_count: i32,
    pub post_count: i32,
    pub last_post_id: Option<i64>,
}

#[derive(Debug, Clone, FromRow)]
pub struct BoardLastPostSummary {
    pub board_id: i64,
    pub post_id: i64,
    pub topic_id: i64,
    pub topic_title: String,
    pub topic_slug: String,
    pub author_id: Option<i64>,
    pub author_name_snapshot: String,
    pub author_has_uploaded_avatar: bool,
    pub author_avatar_url: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct TopicLastPostInfo {
    pub post_id: i64,
    pub author_id: Option<i64>,
    pub author_name_snapshot: String,
    pub author_has_uploaded_avatar: bool,
    pub author_avatar_url: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ForumStatsRecord {
    pub total_topics: i64,
    pub total_posts: i64,
    pub total_members: i64,
    pub newest_member_id: Option<i64>,
    pub newest_member_name: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PostWithAuthorRecord {
    pub id: i64,
    pub topic_id: i64,
    pub board_id: i64,
    pub author_id: Option<i64>,
    pub author_name_snapshot: String,
    pub author_group_name: Option<String>,
    pub author_is_staff: bool,
    pub author_is_admin: bool,
    pub author_post_count: i32,
    pub author_custom_title: String,
    pub author_signature_html: String,
    pub author_has_avatar: bool,
    pub author_joined_at: Option<DateTime<Utc>>,
    pub subject: String,
    pub body_raw: String,
    pub body_format: String,
    pub body_html_cache: String,
    pub is_approved: bool,
    pub deleted_at: Option<DateTime<Utc>>,
    pub edited_at: Option<DateTime<Utc>>,
    pub edit_reason: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PostRevisionRecord {
    pub id: i64,
    pub post_id: i64,
    pub editor_id: Option<i64>,
    pub editor_name_snapshot: String,
    pub subject: String,
    pub body_raw: String,
    pub body_format: String,
    pub edit_reason: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecentPostRecord {
    pub post_id: i64,
    pub topic_id: i64,
    pub board_id: i64,
    pub board_name: String,
    pub board_slug: String,
    pub topic_title: String,
    pub topic_slug: String,
    pub author_id: Option<i64>,
    pub author_name_snapshot: String,
    pub body_html_cache: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct TopicReplyBanRecord {
    pub topic_id: i64,
    pub user_id: i64,
    pub reason: String,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct TopicRecord {
    pub id: i64,
    pub board_id: i64,
    pub prefix_id: Option<i64>,
    pub author_id: Option<i64>,
    pub author_name_snapshot: String,
    pub title: String,
    pub slug: String,
    pub is_sticky: bool,
    pub is_locked: bool,
    pub is_approved: bool,
    pub view_count: i64,
    pub reply_count: i32,
    pub first_post_id: Option<i64>,
    pub last_post_id: Option<i64>,
    pub last_post_at: DateTime<Utc>,
    pub poll_id: Option<i64>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PostRecord {
    pub id: i64,
    pub topic_id: i64,
    pub board_id: i64,
    pub author_id: Option<i64>,
    pub author_name_snapshot: String,
    pub subject: String,
    pub body_raw: String,
    pub body_format: String,
    pub body_html_cache: String,
    pub is_approved: bool,
    pub deleted_at: Option<DateTime<Utc>>,
    pub edited_at: Option<DateTime<Utc>>,
    pub edit_reason: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct SearchHitRecord {
    pub post_id: i64,
    pub topic_id: i64,
    pub board_id: i64,
    pub author_id: Option<i64>,
    pub author_name_snapshot: String,
    pub topic_title: String,
    pub topic_slug: String,
    pub subject: String,
    pub snippet: String,
    pub rank: f32,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct CreateTopicInput {
    pub board_id: BoardId,
    pub prefix_id: Option<i64>,
    pub author_id: UserId,
    pub author_name_snapshot: String,
    pub title: String,
    pub slug: String,
    pub body_raw: String,
    pub body_format: BodyFormat,
    pub is_approved: bool,
    pub ip_addr: Option<IpNetwork>,
    pub ts_config: String,
}

#[derive(Debug, Clone)]
pub struct CreateReplyInput {
    pub topic_id: TopicId,
    pub author_id: UserId,
    pub author_name_snapshot: String,
    pub subject: String,
    pub body_raw: String,
    pub body_format: BodyFormat,
    pub is_approved: bool,
    pub ip_addr: Option<IpNetwork>,
    pub ts_config: String,
}

#[derive(Debug, Clone, Default)]
pub struct CounterRecalcSummary {
    pub topics_updated: u64,
    pub boards_updated: u64,
    pub users_updated: u64,
}

pub struct ForumRepo;

impl ForumRepo {
    pub async fn create_category(
        pool: &PgPool,
        name: &str,
        slug: &str,
        sort_order: i32,
    ) -> Result<CategoryRecord, DbError> {
        let rec = sqlx::query_as::<_, CategoryRecord>(
            "INSERT INTO categories (name, slug, sort_order)
             VALUES ($1, $2, $3)
             RETURNING id, name, slug, sort_order, is_collapsed_default",
        )
        .bind(name)
        .bind(slug)
        .bind(sort_order)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_board(
        pool: &PgPool,
        category_id: CategoryId,
        parent_board_id: Option<BoardId>,
        permission_profile_id: i64,
        name: &str,
        slug: &str,
        description: &str,
        sort_order: i32,
        count_posts: bool,
    ) -> Result<BoardRecord, DbError> {
        let rec = sqlx::query_as::<_, BoardRecord>(
            "INSERT INTO boards (
                category_id, parent_board_id, permission_profile_id,
                name, slug, description, sort_order, count_posts
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             RETURNING id, category_id, parent_board_id, permission_profile_id,
                       name, slug, description, sort_order, count_posts,
                       require_prefix, is_recycle_bin, redirect_url,
                       override_theme_id, lock_override_theme,
                       topic_count, post_count, last_post_id",
        )
        .bind(category_id.0)
        .bind(parent_board_id.map(|b| b.0))
        .bind(permission_profile_id)
        .bind(name)
        .bind(slug)
        .bind(description)
        .bind(sort_order)
        .bind(count_posts)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn list_categories_and_boards(
        pool: &PgPool,
    ) -> Result<(Vec<CategoryRecord>, Vec<BoardRecord>), DbError> {
        let cats_fut = sqlx::query_as::<_, CategoryRecord>(
            "SELECT id, name, slug, sort_order, is_collapsed_default
             FROM categories
             ORDER BY sort_order ASC, id ASC",
        )
        .fetch_all(pool);

        let boards_fut = sqlx::query_as::<_, BoardRecord>(
            "SELECT id, category_id, parent_board_id, permission_profile_id,
                    name, slug, description, sort_order, count_posts,
                    require_prefix, is_recycle_bin, redirect_url,
                    override_theme_id, lock_override_theme,
                    topic_count, post_count, last_post_id
             FROM boards
             ORDER BY category_id ASC, sort_order ASC, id ASC",
        )
        .fetch_all(pool);

        tokio::try_join!(cats_fut, boards_fut).map_err(DbError::from)
    }

    pub async fn list_child_boards(
        pool: &PgPool,
        parent_board_id: BoardId,
    ) -> Result<Vec<BoardRecord>, DbError> {
        let rows = sqlx::query_as::<_, BoardRecord>(
            "SELECT id, category_id, parent_board_id, permission_profile_id,
                    name, slug, description, sort_order, count_posts,
                    require_prefix, is_recycle_bin, redirect_url,
                    override_theme_id, lock_override_theme,
                    topic_count, post_count, last_post_id
             FROM boards
             WHERE parent_board_id = $1
             ORDER BY sort_order ASC, id ASC",
        )
        .bind(parent_board_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_board(
        pool: &PgPool,
        board_id: BoardId,
    ) -> Result<Option<BoardRecord>, DbError> {
        let rec = sqlx::query_as::<_, BoardRecord>(
            "SELECT id, category_id, parent_board_id, permission_profile_id,
                    name, slug, description, sort_order, count_posts,
                    require_prefix, is_recycle_bin, redirect_url,
                    override_theme_id, lock_override_theme,
                    topic_count, post_count, last_post_id
             FROM boards
             WHERE id = $1",
        )
        .bind(board_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn list_board_topics(
        pool: &PgPool,
        board_id: BoardId,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TopicRecord>, DbError> {
        let rows = sqlx::query_as::<_, TopicRecord>(
            "SELECT id, board_id, prefix_id, author_id, author_name_snapshot,
                    title, slug, is_sticky, is_locked, is_approved,
                    view_count, reply_count, first_post_id, last_post_id,
                    last_post_at, poll_id, deleted_at, created_at
             FROM topics
             WHERE board_id = $1 AND deleted_at IS NULL AND is_approved = TRUE
             ORDER BY is_sticky DESC, last_post_at DESC, id DESC
             LIMIT $2 OFFSET $3",
        )
        .bind(board_id.0)
        .bind(limit.clamp(1, 200))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list_board_topics_filtered(
        pool: &PgPool,
        board_id: BoardId,
        viewer_id: Option<UserId>,
        prefix_id: Option<i64>,
        sort: &str,
        filter: &str,
        show_hidden: bool,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TopicRecord>, DbError> {
        let order_sql = match sort {
            "created" => "t.is_sticky DESC, t.created_at DESC, t.id DESC",
            "replies" => "t.is_sticky DESC, t.reply_count DESC, t.last_post_at DESC, t.id DESC",
            "views" => "t.is_sticky DESC, t.view_count DESC, t.last_post_at DESC, t.id DESC",
            "rating" => {
                "t.is_sticky DESC, t.rating_avg DESC, t.rating_count DESC, t.last_post_at DESC, t.id DESC"
            }
            "title" => "t.is_sticky DESC, LOWER(t.title) ASC, t.id DESC",
            _ => "t.is_sticky DESC, t.last_post_at DESC, t.id DESC",
        };
        let filter_sql = match filter {
            "unanswered" => "AND t.reply_count = 0",
            "polls" => "AND t.poll_id IS NOT NULL",
            "solved" => "AND t.solution_post_id IS NOT NULL",
            "unsolved" => "AND t.solution_post_id IS NULL",
            "mine" if viewer_id.is_some() => "AND t.author_id = $2",
            "unread" if viewer_id.is_some() => {
                "AND t.last_post_id IS NOT NULL AND NOT COALESCE(trs.is_unwatched, FALSE)
                 AND t.last_post_id > GREATEST(
                     COALESCE(u.read_cutoff_post_id, 0),
                     COALESCE(brs.mark_read_cutoff_post_id, 0),
                     COALESCE(trs.last_read_post_id, 0)
                 )"
            }
            _ => "",
        };

        let sql = format!(
            "SELECT t.id, t.board_id, t.prefix_id, t.author_id, t.author_name_snapshot,
                    t.title, t.slug, t.is_sticky, t.is_locked, t.is_approved,
                    t.view_count, t.reply_count, t.first_post_id, t.last_post_id,
                    t.last_post_at, t.poll_id, t.deleted_at, t.created_at
             FROM topics t
             LEFT JOIN users u ON u.id = $2
             LEFT JOIN topic_read_state trs ON trs.topic_id = t.id AND trs.user_id = $2
             LEFT JOIN board_read_state brs ON brs.board_id = t.board_id AND brs.user_id = $2
             WHERE t.board_id = $1
               AND t.deleted_at IS NULL
               AND t.is_approved = TRUE
               AND ($3::bigint IS NULL OR t.prefix_id = $3)
               AND ($4::bool OR $2::bigint IS NULL OR NOT COALESCE(trs.is_hidden, FALSE))
               {filter_sql}
             ORDER BY {order_sql}
             LIMIT $5 OFFSET $6"
        );
        let rows = sqlx::query_as::<_, TopicRecord>(sqlx::AssertSqlSafe(sql))
            .bind(board_id.0)
            .bind(viewer_id.map(|u| u.0))
            .bind(prefix_id)
            .bind(show_hidden)
            .bind(limit.clamp(1, 200))
            .bind(offset.max(0))
            .fetch_all(pool)
            .await?;
        Ok(rows)
    }

    pub async fn get_topic(
        pool: &PgPool,
        topic_id: TopicId,
    ) -> Result<Option<TopicRecord>, DbError> {
        let rec = sqlx::query_as::<_, TopicRecord>(
            "SELECT id, board_id, prefix_id, author_id, author_name_snapshot,
                    title, slug, is_sticky, is_locked, is_approved,
                    view_count, reply_count, first_post_id, last_post_id,
                    last_post_at, poll_id, deleted_at, created_at
             FROM topics
             WHERE id = $1",
        )
        .bind(topic_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn list_topic_posts(
        pool: &PgPool,
        topic_id: TopicId,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<PostRecord>, DbError> {
        let rows = sqlx::query_as::<_, PostRecord>(
            "SELECT id, topic_id, board_id, author_id, author_name_snapshot,
                    subject, body_raw, body_format, body_html_cache,
                    is_approved, deleted_at, edited_at, edit_reason, created_at
             FROM posts
             WHERE topic_id = $1 AND deleted_at IS NULL AND is_approved = TRUE
             ORDER BY created_at ASC, id ASC
             LIMIT $2 OFFSET $3",
        )
        .bind(topic_id.0)
        .bind(limit.clamp(1, 200))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Atomically creates a topic, its opening post (with HTML cache & FTS vector),
    /// updates board/user counters, and sets author read state.
    pub async fn create_topic(
        pool: &PgPool,
        input: CreateTopicInput,
    ) -> Result<(TopicRecord, PostRecord), DbError> {
        let ts_cfg = validate_ts_config(&input.ts_config)?;
        let format_str = format_to_str(input.body_format);
        let (body_html_cache, body_plain) = render_and_plain(&input.body_raw, input.body_format);

        let mut tx = pool.begin().await?;

        let count_posts: Option<bool> =
            sqlx::query_scalar("SELECT count_posts FROM boards WHERE id = $1 FOR UPDATE")
                .bind(input.board_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(count_posts) = count_posts else {
            return Err(DbError::NotFound(format!("board {}", input.board_id.0)));
        };

        let mut topic = sqlx::query_as::<_, TopicRecord>(
            "INSERT INTO topics (
                board_id, prefix_id, author_id, author_name_snapshot,
                title, slug, is_approved
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             RETURNING id, board_id, prefix_id, author_id, author_name_snapshot,
                       title, slug, is_sticky, is_locked, is_approved,
                       view_count, reply_count, first_post_id, last_post_id,
                       last_post_at, poll_id, deleted_at, created_at",
        )
        .bind(input.board_id.0)
        .bind(input.prefix_id)
        .bind(input.author_id.0)
        .bind(&input.author_name_snapshot)
        .bind(&input.title)
        .bind(&input.slug)
        .bind(input.is_approved)
        .fetch_one(&mut *tx)
        .await?;

        let post = sqlx::query_as::<_, PostRecord>(
            "INSERT INTO posts (
                topic_id, board_id, author_id, author_name_snapshot,
                subject, body_raw, body_format, body_html_cache, render_version,
                is_approved, ip_addr, search_tsv
             )
             VALUES (
                $1, $2, $3, $4,
                $5, $6, $7, $8, 1,
                $9, $10,
                setweight(to_tsvector($11::regconfig, COALESCE($5, '')), 'A') ||
                setweight(to_tsvector($11::regconfig, COALESCE($12, '')), 'B')
             )
             RETURNING id, topic_id, board_id, author_id, author_name_snapshot,
                       subject, body_raw, body_format, body_html_cache,
                       is_approved, deleted_at, edited_at, edit_reason, created_at",
        )
        .bind(topic.id)
        .bind(input.board_id.0)
        .bind(input.author_id.0)
        .bind(&input.author_name_snapshot)
        .bind(&input.title)
        .bind(&input.body_raw)
        .bind(format_str)
        .bind(&body_html_cache)
        .bind(input.is_approved)
        .bind(input.ip_addr)
        .bind(&ts_cfg)
        .bind(&body_plain)
        .fetch_one(&mut *tx)
        .await?;

        if input.is_approved {
            topic = sqlx::query_as::<_, TopicRecord>(
                "UPDATE topics
                 SET first_post_id = $2,
                     last_post_id = $2,
                     last_post_at = $3,
                     reply_count = 0,
                     updated_at = NOW()
                 WHERE id = $1
                 RETURNING id, board_id, prefix_id, author_id, author_name_snapshot,
                           title, slug, is_sticky, is_locked, is_approved,
                           view_count, reply_count, first_post_id, last_post_id,
                           last_post_at, poll_id, deleted_at, created_at",
            )
            .bind(topic.id)
            .bind(post.id)
            .bind(post.created_at)
            .fetch_one(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE boards
                 SET topic_count = topic_count + 1,
                     post_count = post_count + 1,
                     last_post_id = $2
                 WHERE id = $1",
            )
            .bind(input.board_id.0)
            .bind(post.id)
            .execute(&mut *tx)
            .await?;

            if count_posts {
                sqlx::query(
                    "UPDATE users
                     SET topic_count = topic_count + 1,
                         post_count = post_count + 1,
                         updated_at = NOW()
                     WHERE id = $1",
                )
                .bind(input.author_id.0)
                .execute(&mut *tx)
                .await?;
            }
        } else {
            topic = sqlx::query_as::<_, TopicRecord>(
                "UPDATE topics
                 SET first_post_id = $2,
                     updated_at = NOW()
                 WHERE id = $1
                 RETURNING id, board_id, prefix_id, author_id, author_name_snapshot,
                           title, slug, is_sticky, is_locked, is_approved,
                           view_count, reply_count, first_post_id, last_post_id,
                           last_post_at, poll_id, deleted_at, created_at",
            )
            .bind(topic.id)
            .bind(post.id)
            .fetch_one(&mut *tx)
            .await?;
        }

        // Author has read their own opening post.
        sqlx::query(
            "INSERT INTO topic_read_state (user_id, topic_id, last_read_post_id, updated_at)
             VALUES ($1, $2, $3, NOW())
             ON CONFLICT (user_id, topic_id) DO UPDATE
             SET last_read_post_id = GREATEST(topic_read_state.last_read_post_id, EXCLUDED.last_read_post_id),
                 is_unwatched = FALSE,
                 is_hidden = FALSE,
                 updated_at = NOW()",
        )
        .bind(input.author_id.0)
        .bind(topic.id)
        .bind(post.id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok((topic, post))
    }

    /// Atomically inserts a reply into an existing topic and updates topic/board/user counters.
    pub async fn create_reply(
        pool: &PgPool,
        input: CreateReplyInput,
    ) -> Result<PostRecord, DbError> {
        let ts_cfg = validate_ts_config(&input.ts_config)?;
        let format_str = format_to_str(input.body_format);
        let (body_html_cache, body_plain) = render_and_plain(&input.body_raw, input.body_format);

        let mut tx = pool.begin().await?;

        let topic_row: Option<(i64, Option<DateTime<Utc>>)> =
            sqlx::query_as("SELECT board_id, deleted_at FROM topics WHERE id = $1 FOR UPDATE")
                .bind(input.topic_id.0)
                .fetch_optional(&mut *tx)
                .await?;

        let Some((board_id, deleted_at)) = topic_row else {
            return Err(DbError::NotFound(format!("topic {}", input.topic_id.0)));
        };
        if deleted_at.is_some() {
            return Err(DbError::Conflict(format!(
                "topic {} is deleted",
                input.topic_id.0
            )));
        }

        let count_posts: bool =
            sqlx::query_scalar("SELECT count_posts FROM boards WHERE id = $1 FOR UPDATE")
                .bind(board_id)
                .fetch_one(&mut *tx)
                .await?;

        let post = sqlx::query_as::<_, PostRecord>(
            "INSERT INTO posts (
                topic_id, board_id, author_id, author_name_snapshot,
                subject, body_raw, body_format, body_html_cache, render_version,
                is_approved, ip_addr, search_tsv
             )
             VALUES (
                $1, $2, $3, $4,
                $5, $6, $7, $8, 1,
                $9, $10,
                setweight(to_tsvector($11::regconfig, COALESCE($5, '')), 'A') ||
                setweight(to_tsvector($11::regconfig, COALESCE($12, '')), 'B')
             )
             RETURNING id, topic_id, board_id, author_id, author_name_snapshot,
                       subject, body_raw, body_format, body_html_cache,
                       is_approved, deleted_at, edited_at, edit_reason, created_at",
        )
        .bind(input.topic_id.0)
        .bind(board_id)
        .bind(input.author_id.0)
        .bind(&input.author_name_snapshot)
        .bind(&input.subject)
        .bind(&input.body_raw)
        .bind(format_str)
        .bind(&body_html_cache)
        .bind(input.is_approved)
        .bind(input.ip_addr)
        .bind(&ts_cfg)
        .bind(&body_plain)
        .fetch_one(&mut *tx)
        .await?;

        if input.is_approved {
            sqlx::query(
                "UPDATE topics
                 SET reply_count = reply_count + 1,
                     last_post_id = $2,
                     last_post_at = $3,
                     updated_at = NOW()
                 WHERE id = $1",
            )
            .bind(input.topic_id.0)
            .bind(post.id)
            .bind(post.created_at)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE boards
                 SET post_count = post_count + 1,
                     last_post_id = $2
                 WHERE id = $1",
            )
            .bind(board_id)
            .bind(post.id)
            .execute(&mut *tx)
            .await?;

            if count_posts {
                sqlx::query(
                    "UPDATE users
                     SET post_count = post_count + 1,
                         updated_at = NOW()
                     WHERE id = $1",
                )
                .bind(input.author_id.0)
                .execute(&mut *tx)
                .await?;
            }
        }

        // Spec #5 Section 3.2: author never sees their own new reply as unread.
        sqlx::query(
            "INSERT INTO topic_read_state (user_id, topic_id, last_read_post_id, is_unwatched, is_hidden, updated_at)
             VALUES ($1, $2, $3, FALSE, FALSE, NOW())
             ON CONFLICT (user_id, topic_id) DO UPDATE
             SET last_read_post_id = GREATEST(topic_read_state.last_read_post_id, EXCLUDED.last_read_post_id),
                 is_unwatched = FALSE,
                 is_hidden = FALSE,
                 updated_at = NOW()",
        )
        .bind(input.author_id.0)
        .bind(input.topic_id.0)
        .bind(post.id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(post)
    }

    /// Soft-deletes a post (or the whole topic if deleting its opening post) and recomputes counters.
    pub async fn soft_delete_post(
        pool: &PgPool,
        post_id: PostId,
        deleted_by: UserId,
        reason: &str,
    ) -> Result<(), DbError> {
        type SoftDeletePostRow = (i64, i64, Option<i64>, bool, Option<DateTime<Utc>>);
        let mut tx = pool.begin().await?;

        let post_row: Option<SoftDeletePostRow> = sqlx::query_as(
            "SELECT p.topic_id, p.board_id, p.author_id, p.is_approved, p.deleted_at
                 FROM posts p
                 WHERE p.id = $1
                 FOR UPDATE",
        )
        .bind(post_id.0)
        .fetch_optional(&mut *tx)
        .await?;

        let Some((topic_id, board_id, _author_id, _was_approved, already_deleted)) = post_row
        else {
            return Err(DbError::NotFound(format!("post {}", post_id.0)));
        };

        if already_deleted.is_some() {
            tx.commit().await?;
            return Ok(());
        }

        let first_post_id: Option<i64> =
            sqlx::query_scalar("SELECT first_post_id FROM topics WHERE id = $1 FOR UPDATE")
                .bind(topic_id)
                .fetch_one(&mut *tx)
                .await?;

        let count_posts: bool =
            sqlx::query_scalar("SELECT count_posts FROM boards WHERE id = $1 FOR UPDATE")
                .bind(board_id)
                .fetch_one(&mut *tx)
                .await?;

        let is_opening_post = first_post_id == Some(post_id.0);

        if is_opening_post {
            sqlx::query(
                "UPDATE topics
                 SET deleted_at = NOW(), deleted_by = $2, delete_reason = $3, updated_at = NOW()
                 WHERE id = $1 AND deleted_at IS NULL",
            )
            .bind(topic_id)
            .bind(deleted_by.0)
            .bind(reason)
            .execute(&mut *tx)
            .await?;

            if count_posts {
                // Collect affected authors before marking posts deleted so counts stay exact.
                let author_deltas: Vec<(i64, i64)> = sqlx::query_as(
                    "SELECT author_id, COUNT(*)::bigint
                     FROM posts
                     WHERE topic_id = $1 AND deleted_at IS NULL AND is_approved = TRUE AND author_id IS NOT NULL
                     GROUP BY author_id",
                )
                .bind(topic_id)
                .fetch_all(&mut *tx)
                .await?;

                for (uid, cnt) in author_deltas {
                    sqlx::query(
                        "UPDATE users
                         SET post_count = GREATEST(0, post_count - $2::int),
                             updated_at = NOW()
                         WHERE id = $1",
                    )
                    .bind(uid)
                    .bind(cnt)
                    .execute(&mut *tx)
                    .await?;
                }

                let topic_author: Option<i64> =
                    sqlx::query_scalar("SELECT author_id FROM topics WHERE id = $1")
                        .bind(topic_id)
                        .fetch_one(&mut *tx)
                        .await?;
                if let Some(ta) = topic_author {
                    sqlx::query(
                        "UPDATE users
                         SET topic_count = GREATEST(0, topic_count - 1),
                             updated_at = NOW()
                         WHERE id = $1",
                    )
                    .bind(ta)
                    .execute(&mut *tx)
                    .await?;
                }
            }

            sqlx::query(
                "UPDATE posts
                 SET deleted_at = NOW(), deleted_by = $2, delete_reason = $3
                 WHERE topic_id = $1 AND deleted_at IS NULL",
            )
            .bind(topic_id)
            .bind(deleted_by.0)
            .bind(reason)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE posts
                 SET deleted_at = NOW(), deleted_by = $2, delete_reason = $3
                 WHERE id = $1",
            )
            .bind(post_id.0)
            .bind(deleted_by.0)
            .bind(reason)
            .execute(&mut *tx)
            .await?;

            if count_posts
                && _was_approved
                && let Some(uid) = _author_id
            {
                sqlx::query(
                    "UPDATE users
                     SET post_count = GREATEST(0, post_count - 1),
                         updated_at = NOW()
                     WHERE id = $1",
                )
                .bind(uid)
                .execute(&mut *tx)
                .await?;
            }
        }

        recompute_topic_row(&mut tx, topic_id).await?;
        recompute_board_row(&mut tx, board_id).await?;

        tx.commit().await?;
        Ok(())
    }

    /// Permission-filtered PostgreSQL Full-Text Search (Spec #3 Section 5).
    pub async fn search_posts(
        pool: &PgPool,
        allowed_board_ids: &[BoardId],
        raw_query: &str,
        ts_config: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<SearchHitRecord>, DbError> {
        if allowed_board_ids.is_empty() || raw_query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let ts_cfg = validate_ts_config(ts_config)?;
        let board_ids: Vec<i64> = allowed_board_ids.iter().map(|b| b.0).collect();

        let rows = sqlx::query_as::<_, SearchHitRecord>(
            "SELECT p.id AS post_id,
                    p.topic_id,
                    p.board_id,
                    p.author_id,
                    p.author_name_snapshot,
                    t.title AS topic_title,
                    t.slug AS topic_slug,
                    p.subject,
                    ts_headline($1::regconfig, p.body_raw, query, 'MaxFragments=2, MaxWords=25, MinWords=10') AS snippet,
                    ts_rank_cd(p.search_tsv, query) AS rank,
                    p.created_at
             FROM posts p
             JOIN topics t ON t.id = p.topic_id
             CROSS JOIN websearch_to_tsquery($1::regconfig, $2) AS query
             WHERE p.board_id = ANY($3)
               AND p.deleted_at IS NULL AND p.is_approved = TRUE
               AND t.deleted_at IS NULL AND t.is_approved = TRUE
               AND p.search_tsv @@ query
             ORDER BY rank DESC, p.created_at DESC
             LIMIT $4 OFFSET $5",
        )
        .bind(&ts_cfg)
        .bind(raw_query)
        .bind(&board_ids)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;

        Ok(rows)
    }

    /// Batch-flushes buffered topic view counts via `UNNEST`.
    pub async fn flush_view_counts(
        pool: &PgPool,
        deltas: &[(TopicId, i64)],
    ) -> Result<u64, DbError> {
        if deltas.is_empty() {
            return Ok(0);
        }
        let ids: Vec<i64> = deltas.iter().map(|(t, _)| t.0).collect();
        let counts: Vec<i64> = deltas.iter().map(|(_, d)| (*d).max(0)).collect();

        let res = sqlx::query(
            "UPDATE topics AS t
             SET view_count = t.view_count + v.delta
             FROM (SELECT * FROM UNNEST($1::bigint[], $2::bigint[])) AS v(id, delta)
             WHERE t.id = v.id AND v.delta > 0",
        )
        .bind(&ids)
        .bind(&counts)
        .execute(pool)
        .await?;

        Ok(res.rows_affected())
    }

    /// Idempotent recalculation of all `topics`, `boards`, and `users` counters & post pointers.
    pub async fn recalculate_all_counters(pool: &PgPool) -> Result<CounterRecalcSummary, DbError> {
        let mut tx = pool.begin().await?;

        let topics_res = sqlx::query(
            "WITH post_agg AS (
                 SELECT p.topic_id,
                        GREATEST(COUNT(*) - 1, 0)::int AS reply_cnt,
                        (ARRAY_AGG(p.id ORDER BY p.created_at ASC, p.id ASC))[1] AS first_id,
                        (ARRAY_AGG(p.id ORDER BY p.created_at DESC, p.id DESC))[1] AS last_id,
                        MAX(p.created_at) AS last_at
                 FROM posts p
                 WHERE p.deleted_at IS NULL AND p.is_approved = TRUE
                 GROUP BY p.topic_id
             )
             UPDATE topics t
             SET reply_count = CASE
                     WHEN t.deleted_at IS NULL AND t.is_approved = TRUE THEN COALESCE(pa.reply_cnt, 0)
                     ELSE 0
                 END,
                 first_post_id = COALESCE(pa.first_id, t.first_post_id),
                 last_post_id = pa.last_id,
                 last_post_at = COALESCE(pa.last_at, t.created_at),
                 updated_at = NOW()
             FROM (
                 SELECT id FROM topics
             ) all_t
             LEFT JOIN post_agg pa ON pa.topic_id = all_t.id
             WHERE t.id = all_t.id",
        )
        .execute(&mut *tx)
        .await?;

        let boards_res = sqlx::query(
            "WITH topic_agg AS (
                 SELECT board_id, COUNT(*)::int AS topic_cnt
                 FROM topics
                 WHERE deleted_at IS NULL AND is_approved = TRUE
                 GROUP BY board_id
             ),
             post_agg AS (
                 SELECT p.board_id,
                        COUNT(*)::int AS post_cnt,
                        (ARRAY_AGG(p.id ORDER BY p.created_at DESC, p.id DESC))[1] AS last_id
                 FROM posts p
                 JOIN topics t ON t.id = p.topic_id
                 WHERE p.deleted_at IS NULL AND p.is_approved = TRUE
                   AND t.deleted_at IS NULL AND t.is_approved = TRUE
                 GROUP BY p.board_id
             )
             UPDATE boards b
             SET topic_count = COALESCE(ta.topic_cnt, 0),
                 post_count = COALESCE(pa.post_cnt, 0),
                 last_post_id = pa.last_id
             FROM (SELECT id FROM boards) all_b
             LEFT JOIN topic_agg ta ON ta.board_id = all_b.id
             LEFT JOIN post_agg pa ON pa.board_id = all_b.id
             WHERE b.id = all_b.id",
        )
        .execute(&mut *tx)
        .await?;

        let users_res = sqlx::query(
            "WITH topic_agg AS (
                 SELECT t.author_id AS user_id, COUNT(*)::int AS topic_cnt
                 FROM topics t
                 JOIN boards b ON b.id = t.board_id
                 WHERE t.deleted_at IS NULL AND t.is_approved = TRUE
                   AND b.count_posts = TRUE AND t.author_id IS NOT NULL
                 GROUP BY t.author_id
             ),
             post_agg AS (
                 SELECT p.author_id AS user_id, COUNT(*)::int AS post_cnt
                 FROM posts p
                 JOIN topics t ON t.id = p.topic_id
                 JOIN boards b ON b.id = p.board_id
                 WHERE p.deleted_at IS NULL AND p.is_approved = TRUE
                   AND t.deleted_at IS NULL AND t.is_approved = TRUE
                   AND b.count_posts = TRUE AND p.author_id IS NOT NULL
                 GROUP BY p.author_id
             )
             UPDATE users u
             SET topic_count = COALESCE(ta.topic_cnt, 0),
                 post_count = COALESCE(pa.post_cnt, 0),
                 updated_at = NOW()
             FROM (SELECT id FROM users) all_u
             LEFT JOIN topic_agg ta ON ta.user_id = all_u.id
             LEFT JOIN post_agg pa ON pa.user_id = all_u.id
             WHERE u.id = all_u.id",
        )
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(CounterRecalcSummary {
            topics_updated: topics_res.rows_affected(),
            boards_updated: boards_res.rows_affected(),
            users_updated: users_res.rows_affected(),
        })
    }

    pub async fn load_board_last_posts(
        pool: &PgPool,
        board_ids: &[BoardId],
    ) -> Result<HashMap<BoardId, BoardLastPostSummary>, DbError> {
        if board_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids: Vec<i64> = board_ids.iter().map(|b| b.0).collect();
        let rows = sqlx::query_as::<_, BoardLastPostSummary>(
            "SELECT b.id AS board_id,
                    p.id AS post_id,
                    p.topic_id,
                    t.title AS topic_title,
                    t.slug AS topic_slug,
                    p.author_id,
                    p.author_name_snapshot,
                    (u.avatar_attachment_id IS NOT NULL) AS author_has_uploaded_avatar,
                    u.avatar_url AS author_avatar_url,
                    p.created_at
             FROM boards b
             JOIN posts p ON p.id = b.last_post_id
             JOIN topics t ON t.id = p.topic_id
             LEFT JOIN users u ON u.id = p.author_id
             WHERE b.id = ANY($1)
               AND p.deleted_at IS NULL AND p.is_approved = TRUE
               AND t.deleted_at IS NULL AND t.is_approved = TRUE",
        )
        .bind(&ids)
        .fetch_all(pool)
        .await?;

        Ok(rows.into_iter().map(|r| (BoardId(r.board_id), r)).collect())
    }

    pub async fn load_topic_last_posts(
        pool: &PgPool,
        last_post_ids: &[PostId],
    ) -> Result<HashMap<PostId, TopicLastPostInfo>, DbError> {
        if last_post_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids: Vec<i64> = last_post_ids.iter().map(|p| p.0).collect();
        let rows = sqlx::query_as::<_, TopicLastPostInfo>(
            "SELECT p.id AS post_id,
                    p.author_id,
                    p.author_name_snapshot,
                    (u.avatar_attachment_id IS NOT NULL) AS author_has_uploaded_avatar,
                    u.avatar_url AS author_avatar_url
             FROM posts p
             LEFT JOIN users u ON u.id = p.author_id
             WHERE p.id = ANY($1)",
        )
        .bind(&ids)
        .fetch_all(pool)
        .await?;

        Ok(rows.into_iter().map(|r| (PostId(r.post_id), r)).collect())
    }

    /// Returns the subset of `topic_ids` that contain at least one visible post with an attachment.
    pub async fn load_topic_attachment_flags(
        pool: &PgPool,
        topic_ids: &[i64],
    ) -> Result<HashSet<i64>, DbError> {
        if topic_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let rows: Vec<i64> = sqlx::query_scalar(
            "SELECT DISTINCT p.topic_id
             FROM posts p
             JOIN attachments a ON a.post_id = p.id
             WHERE p.topic_id = ANY($1)
               AND p.deleted_at IS NULL
               AND p.is_approved = TRUE
               AND a.is_avatar = FALSE",
        )
        .bind(topic_ids)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Returns the subset of `topic_ids` in which `user_id` has authored a visible post.
    pub async fn load_user_participated_topics(
        pool: &PgPool,
        user_id: UserId,
        topic_ids: &[i64],
    ) -> Result<HashSet<i64>, DbError> {
        if topic_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let rows: Vec<i64> = sqlx::query_scalar(
            "SELECT DISTINCT topic_id
             FROM posts
             WHERE topic_id = ANY($1)
               AND author_id = $2
               AND deleted_at IS NULL
               AND is_approved = TRUE",
        )
        .bind(topic_ids)
        .bind(user_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Updates a post's cached HTML after attachments or post-processing transforms have been applied.
    pub async fn update_post_html_cache(
        pool: &PgPool,
        post_id: PostId,
        body_html_cache: &str,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE posts SET body_html_cache = $2 WHERE id = $1")
            .bind(post_id.0)
            .bind(body_html_cache)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn load_forum_stats(pool: &PgPool) -> Result<ForumStatsRecord, DbError> {
        let rec = sqlx::query_as::<_, ForumStatsRecord>(
            "SELECT
                 COALESCE((SELECT SUM(topic_count) FROM boards), 0)::bigint AS total_topics,
                 COALESCE((SELECT SUM(post_count) FROM boards), 0)::bigint AS total_posts,
                 (SELECT COUNT(*) FROM users WHERE status = 'active' AND NOT is_bot)::bigint AS total_members,
                 (SELECT id FROM users WHERE status = 'active' AND NOT is_bot ORDER BY id DESC LIMIT 1) AS newest_member_id,
                 (SELECT display_name FROM users WHERE status = 'active' AND NOT is_bot ORDER BY id DESC LIMIT 1) AS newest_member_name",
        )
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn count_board_topics(pool: &PgPool, board_id: BoardId) -> Result<i64, DbError> {
        let cnt: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM topics WHERE board_id = $1 AND deleted_at IS NULL AND is_approved = TRUE",
        )
        .bind(board_id.0)
        .fetch_one(pool)
        .await?;
        Ok(cnt)
    }

    pub async fn count_topic_posts(pool: &PgPool, topic_id: TopicId) -> Result<i64, DbError> {
        let cnt: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM posts WHERE topic_id = $1 AND deleted_at IS NULL AND is_approved = TRUE",
        )
        .bind(topic_id.0)
        .fetch_one(pool)
        .await?;
        Ok(cnt)
    }

    pub async fn list_topic_posts_with_authors(
        pool: &PgPool,
        topic_id: TopicId,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<PostWithAuthorRecord>, DbError> {
        let rows = sqlx::query_as::<_, PostWithAuthorRecord>(
            "SELECT p.id, p.topic_id, p.board_id, p.author_id, p.author_name_snapshot,
                    g.name AS author_group_name,
                    COALESCE(g.is_staff, FALSE) AS author_is_staff,
                    COALESCE(g.is_admin, FALSE) AS author_is_admin,
                    COALESCE(u.post_count, 0) AS author_post_count,
                    COALESCE(u.custom_title, '') AS author_custom_title,
                    COALESCE(u.signature_html_cache, '') AS author_signature_html,
                    (u.avatar_attachment_id IS NOT NULL) AS author_has_avatar,
                    u.created_at AS author_joined_at,
                    p.subject, p.body_raw, p.body_format, p.body_html_cache,
                    p.is_approved, p.deleted_at, p.edited_at, p.edit_reason, p.created_at
             FROM posts p
             LEFT JOIN users u ON u.id = p.author_id
             LEFT JOIN groups g ON g.id = u.primary_group_id
             WHERE p.topic_id = $1 AND p.deleted_at IS NULL AND p.is_approved = TRUE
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

    /// Lists approved visible posts in `topic_id` strictly newer than `after_post_id`
    /// ordered chronologically for live click-to-append (`BP-028`).
    pub async fn list_topic_posts_after(
        pool: &PgPool,
        topic_id: TopicId,
        after_post_id: PostId,
        limit: i64,
    ) -> Result<Vec<PostWithAuthorRecord>, DbError> {
        let rows = sqlx::query_as::<_, PostWithAuthorRecord>(
            "SELECT p.id, p.topic_id, p.board_id, p.author_id, p.author_name_snapshot,
                    g.name AS author_group_name,
                    COALESCE(g.is_staff, FALSE) AS author_is_staff,
                    COALESCE(g.is_admin, FALSE) AS author_is_admin,
                    COALESCE(u.post_count, 0) AS author_post_count,
                    COALESCE(u.custom_title, '') AS author_custom_title,
                    COALESCE(u.signature_html_cache, '') AS author_signature_html,
                    (u.avatar_attachment_id IS NOT NULL) AS author_has_avatar,
                    u.created_at AS author_joined_at,
                    p.subject, p.body_raw, p.body_format, p.body_html_cache,
                    p.is_approved, p.deleted_at, p.edited_at, p.edit_reason, p.created_at
             FROM posts p
             LEFT JOIN users u ON u.id = p.author_id
             LEFT JOIN groups g ON g.id = u.primary_group_id
             WHERE p.topic_id = $1
               AND p.id > $2
               AND p.deleted_at IS NULL
               AND p.is_approved = TRUE
             ORDER BY p.created_at ASC, p.id ASC
             LIMIT $3",
        )
        .bind(topic_id.0)
        .bind(after_post_id.0.max(0))
        .bind(limit.clamp(1, 100))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Counts approved visible posts in `topic_id` with `id > after_post_id`, plus latest author name.
    pub async fn summarize_topic_posts_after(
        pool: &PgPool,
        topic_id: TopicId,
        after_post_id: PostId,
    ) -> Result<(i64, Option<String>, Option<i64>), DbError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::bigint
             FROM posts
             WHERE topic_id = $1
               AND id > $2
               AND deleted_at IS NULL
               AND is_approved = TRUE",
        )
        .bind(topic_id.0)
        .bind(after_post_id.0.max(0))
        .fetch_one(pool)
        .await?;
        if count <= 0 {
            return Ok((0, None, None));
        }
        let latest: Option<(i64, String)> = sqlx::query_as(
            "SELECT id, author_name_snapshot
             FROM posts
             WHERE topic_id = $1
               AND id > $2
               AND deleted_at IS NULL
               AND is_approved = TRUE
             ORDER BY created_at DESC, id DESC
             LIMIT 1",
        )
        .bind(topic_id.0)
        .bind(after_post_id.0.max(0))
        .fetch_optional(pool)
        .await?;
        Ok((
            count,
            latest.as_ref().map(|(_, n)| n.clone()),
            latest.map(|(id, _)| id),
        ))
    }

    /// Counts visible approved posts in `topic_id` with `id <= up_to_post_id` (for accurate live-appended ordinals).
    pub async fn count_topic_posts_up_to(
        pool: &PgPool,
        topic_id: TopicId,
        up_to_post_id: PostId,
    ) -> Result<i64, DbError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::bigint
             FROM posts
             WHERE topic_id = $1
               AND id <= $2
               AND deleted_at IS NULL
               AND is_approved = TRUE",
        )
        .bind(topic_id.0)
        .bind(up_to_post_id.0.max(0))
        .fetch_one(pool)
        .await?;
        Ok(count)
    }

    /// Lists posts inside `topic_id` filtered by Reader Mode (threadmarked posts only),
    /// author ID (`OP Only` or any author), and/or in-thread FTS query.
    #[allow(clippy::too_many_arguments)]
    pub async fn list_topic_posts_filtered(
        pool: &PgPool,
        topic_id: TopicId,
        reader_only: bool,
        author_id: Option<UserId>,
        search_q: Option<&str>,
        ts_config: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<PostWithAuthorRecord>, DbError> {
        let q_clean = search_q.map(str::trim).filter(|s| !s.is_empty());
        let rows = sqlx::query_as::<_, PostWithAuthorRecord>(
            "SELECT p.id, p.topic_id, p.board_id, p.author_id, p.author_name_snapshot,
                    g.name AS author_group_name,
                    COALESCE(g.is_staff, FALSE) AS author_is_staff,
                    COALESCE(g.is_admin, FALSE) AS author_is_admin,
                    COALESCE(u.post_count, 0) AS author_post_count,
                    COALESCE(u.custom_title, '') AS author_custom_title,
                    COALESCE(u.signature_html_cache, '') AS author_signature_html,
                    (u.avatar_attachment_id IS NOT NULL) AS author_has_avatar,
                    u.created_at AS author_joined_at,
                    p.subject, p.body_raw, p.body_format, p.body_html_cache,
                    p.is_approved, p.deleted_at, p.edited_at, p.edit_reason, p.created_at
             FROM posts p
             LEFT JOIN users u ON u.id = p.author_id
             LEFT JOIN groups g ON g.id = u.primary_group_id
             WHERE p.topic_id = $1
               AND p.deleted_at IS NULL
               AND p.is_approved = TRUE
               AND (NOT $2 OR EXISTS (SELECT 1 FROM topic_threadmarks tm WHERE tm.post_id = p.id))
               AND ($3::bigint IS NULL OR p.author_id = $3)
               AND ($4::text IS NULL OR p.search_tsv @@ websearch_to_tsquery($5::regconfig, $4))
             ORDER BY p.created_at ASC, p.id ASC
             LIMIT $6 OFFSET $7",
        )
        .bind(topic_id.0)
        .bind(reader_only)
        .bind(author_id.map(|u| u.0))
        .bind(q_clean)
        .bind(ts_config)
        .bind(limit.clamp(1, 200))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn count_topic_posts_filtered(
        pool: &PgPool,
        topic_id: TopicId,
        reader_only: bool,
        author_id: Option<UserId>,
        search_q: Option<&str>,
        ts_config: &str,
    ) -> Result<i64, DbError> {
        let q_clean = search_q.map(str::trim).filter(|s| !s.is_empty());
        let cnt: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)
             FROM posts p
             WHERE p.topic_id = $1
               AND p.deleted_at IS NULL
               AND p.is_approved = TRUE
               AND (NOT $2 OR EXISTS (SELECT 1 FROM topic_threadmarks tm WHERE tm.post_id = p.id))
               AND ($3::bigint IS NULL OR p.author_id = $3)
               AND ($4::text IS NULL OR p.search_tsv @@ websearch_to_tsquery($5::regconfig, $4))",
        )
        .bind(topic_id.0)
        .bind(reader_only)
        .bind(author_id.map(|u| u.0))
        .bind(q_clean)
        .bind(ts_config)
        .fetch_one(pool)
        .await?;
        Ok(cnt)
    }

    pub async fn get_post(pool: &PgPool, post_id: PostId) -> Result<Option<PostRecord>, DbError> {
        let rec = sqlx::query_as::<_, PostRecord>(
            "SELECT id, topic_id, board_id, author_id, author_name_snapshot,
                    subject, body_raw, body_format, body_html_cache,
                    is_approved, deleted_at, edited_at, edit_reason, created_at
             FROM posts
             WHERE id = $1",
        )
        .bind(post_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    /// Resolves `(topic_id, topic_slug, board_id, page_1_based)` for a visible post permalink.
    pub async fn post_page_location(
        pool: &PgPool,
        post_id: PostId,
        posts_per_page: i32,
    ) -> Result<Option<(TopicId, String, BoardId, i64)>, DbError> {
        let row: Option<(i64, String, i64, DateTime<Utc>)> = sqlx::query_as(
            "SELECT p.topic_id, t.slug, p.board_id, p.created_at
             FROM posts p
             JOIN topics t ON t.id = p.topic_id
             WHERE p.id = $1
               AND p.deleted_at IS NULL AND p.is_approved = TRUE
               AND t.deleted_at IS NULL AND t.is_approved = TRUE",
        )
        .bind(post_id.0)
        .fetch_optional(pool)
        .await?;

        let Some((tid, slug, bid, created_at)) = row else {
            return Ok(None);
        };

        let preceding: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)
             FROM posts
             WHERE topic_id = $1
               AND deleted_at IS NULL AND is_approved = TRUE
               AND (created_at, id) < ($2, $3)",
        )
        .bind(tid)
        .bind(created_at)
        .bind(post_id.0)
        .fetch_one(pool)
        .await?;

        let per_page = i64::from(posts_per_page.max(1));
        let page = (preceding / per_page) + 1;
        Ok(Some((TopicId(tid), slug, BoardId(bid), page)))
    }

    /// Edits a post while strictly preserving its `body_format` (`smf_bbcode` vs `markdown`),
    /// recording `post_revisions`, and respecting `edit_grace_seconds`.
    #[allow(clippy::too_many_arguments)]
    pub async fn edit_post(
        pool: &PgPool,
        post_id: PostId,
        editor_id: UserId,
        editor_name: &str,
        subject: Option<&str>,
        new_body_raw: &str,
        edit_reason: &str,
        edit_grace_seconds: i64,
        ts_config: &str,
    ) -> Result<PostRecord, DbError> {
        let ts_cfg = validate_ts_config(ts_config)?;
        let mut tx = pool.begin().await?;

        let existing = sqlx::query_as::<_, PostRecord>(
            "SELECT id, topic_id, board_id, author_id, author_name_snapshot,
                    subject, body_raw, body_format, body_html_cache,
                    is_approved, deleted_at, edited_at, edit_reason, created_at
             FROM posts
             WHERE id = $1
             FOR UPDATE",
        )
        .bind(post_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("post {}", post_id.0)))?;

        if existing.deleted_at.is_some() {
            return Err(DbError::Conflict("cannot edit a deleted post".to_string()));
        }

        let format = if existing.body_format == "smf_bbcode" {
            BodyFormat::SmfBbcode
        } else {
            BodyFormat::Markdown
        };
        let next_subject = subject
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| existing.subject.clone(), ToOwned::to_owned);

        let (body_html_cache, body_plain) = render_and_plain(new_body_raw, format);

        if existing.body_raw != new_body_raw || existing.subject != next_subject {
            sqlx::query(
                "INSERT INTO post_revisions (
                    post_id, editor_id, editor_name_snapshot, subject,
                    body_raw, body_format, edit_reason
                 )
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(existing.id)
            .bind(editor_id.0)
            .bind(editor_name)
            .bind(&existing.subject)
            .bind(&existing.body_raw)
            .bind(&existing.body_format)
            .bind(edit_reason)
            .execute(&mut *tx)
            .await?;
        }

        let age_secs = (Utc::now() - existing.created_at).num_seconds();
        let outside_grace = age_secs > edit_grace_seconds.max(0) || existing.edited_at.is_some();

        let updated = sqlx::query_as::<_, PostRecord>(
            "UPDATE posts
             SET subject = $2,
                 body_raw = $3,
                 body_html_cache = $4,
                 render_version = render_version + 1,
                 edited_at = CASE WHEN $5 THEN NOW() ELSE edited_at END,
                 edited_by = CASE WHEN $5 THEN $6 ELSE edited_by END,
                 edit_reason = CASE WHEN $5 THEN $7 ELSE edit_reason END,
                 search_tsv = setweight(to_tsvector($8::regconfig, COALESCE($2, '')), 'A') ||
                              setweight(to_tsvector($8::regconfig, COALESCE($9, '')), 'B')
             WHERE id = $1
             RETURNING id, topic_id, board_id, author_id, author_name_snapshot,
                       subject, body_raw, body_format, body_html_cache,
                       is_approved, deleted_at, edited_at, edit_reason, created_at",
        )
        .bind(post_id.0)
        .bind(&next_subject)
        .bind(new_body_raw)
        .bind(&body_html_cache)
        .bind(outside_grace)
        .bind(editor_id.0)
        .bind(edit_reason)
        .bind(&ts_cfg)
        .bind(&body_plain)
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(updated)
    }

    pub async fn list_post_revisions(
        pool: &PgPool,
        post_id: PostId,
    ) -> Result<Vec<PostRevisionRecord>, DbError> {
        let rows = sqlx::query_as::<_, PostRevisionRecord>(
            "SELECT id, post_id, editor_id, editor_name_snapshot, subject,
                    body_raw, body_format, edit_reason, created_at
             FROM post_revisions
             WHERE post_id = $1
             ORDER BY created_at DESC, id DESC",
        )
        .bind(post_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn list_recent_posts(
        pool: &PgPool,
        allowed_board_ids: &[BoardId],
        limit: i64,
        offset: i64,
    ) -> Result<Vec<RecentPostRecord>, DbError> {
        if allowed_board_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = allowed_board_ids.iter().map(|b| b.0).collect();

        let rows = sqlx::query_as::<_, RecentPostRecord>(
            "SELECT p.id AS post_id, p.topic_id, p.board_id,
                    b.name AS board_name, b.slug AS board_slug,
                    t.title AS topic_title, t.slug AS topic_slug,
                    p.author_id, p.author_name_snapshot, p.body_html_cache, p.created_at
             FROM posts p
             JOIN topics t ON t.id = p.topic_id
             JOIN boards b ON b.id = p.board_id
             WHERE p.board_id = ANY($1)
               AND p.deleted_at IS NULL AND p.is_approved = TRUE
               AND t.deleted_at IS NULL AND t.is_approved = TRUE
             ORDER BY p.created_at DESC, p.id DESC
             LIMIT $2 OFFSET $3",
        )
        .bind(&ids)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn list_recent_posts_filtered(
        pool: &PgPool,
        allowed_board_ids: &[BoardId],
        ignored_user_ids: &[i64],
        limit: i64,
        offset: i64,
    ) -> Result<Vec<RecentPostRecord>, DbError> {
        if allowed_board_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = allowed_board_ids.iter().map(|b| b.0).collect();

        let rows = sqlx::query_as::<_, RecentPostRecord>(
            "SELECT p.id AS post_id, p.topic_id, p.board_id,
                    b.name AS board_name, b.slug AS board_slug,
                    t.title AS topic_title, t.slug AS topic_slug,
                    p.author_id, p.author_name_snapshot, p.body_html_cache, p.created_at
             FROM posts p
             JOIN topics t ON t.id = p.topic_id
             JOIN boards b ON b.id = p.board_id
             WHERE p.board_id = ANY($1)
               AND (p.author_id IS NULL OR NOT (p.author_id = ANY($2)))
               AND p.deleted_at IS NULL AND p.is_approved = TRUE
               AND t.deleted_at IS NULL AND t.is_approved = TRUE
             ORDER BY p.created_at DESC, p.id DESC
             LIMIT $3 OFFSET $4",
        )
        .bind(&ids)
        .bind(ignored_user_ids)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn list_topic_recent_posts(
        pool: &PgPool,
        topic_id: TopicId,
        limit: i64,
    ) -> Result<Vec<RecentPostRecord>, DbError> {
        let rows = sqlx::query_as::<_, RecentPostRecord>(
            "SELECT p.id AS post_id, p.topic_id, p.board_id,
                    b.name AS board_name, b.slug AS board_slug,
                    t.title AS topic_title, t.slug AS topic_slug,
                    p.author_id, p.author_name_snapshot, p.body_html_cache, p.created_at
             FROM posts p
             JOIN topics t ON t.id = p.topic_id
             JOIN boards b ON b.id = p.board_id
             WHERE p.topic_id = $1
               AND p.deleted_at IS NULL AND p.is_approved = TRUE
               AND t.deleted_at IS NULL AND t.is_approved = TRUE
             ORDER BY p.created_at DESC, p.id DESC
             LIMIT $2",
        )
        .bind(topic_id.0)
        .bind(limit.clamp(1, 100))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_topic_reply_ban(
        pool: &PgPool,
        topic_id: TopicId,
        user_id: UserId,
    ) -> Result<Option<TopicReplyBanRecord>, DbError> {
        let rec = sqlx::query_as::<_, TopicReplyBanRecord>(
            "SELECT topic_id, user_id, reason, expires_at
             FROM topic_reply_bans
             WHERE topic_id = $1
               AND user_id = $2
               AND (expires_at IS NULL OR expires_at > NOW())",
        )
        .bind(topic_id.0)
        .bind(user_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }
}

async fn recompute_topic_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    topic_id: i64,
) -> Result<(), DbError> {
    sqlx::query(
        "WITH agg AS (
             SELECT COUNT(*)::int AS visible_cnt,
                    (ARRAY_AGG(id ORDER BY created_at ASC, id ASC))[1] AS first_id,
                    (ARRAY_AGG(id ORDER BY created_at DESC, id DESC))[1] AS last_id,
                    MAX(created_at) AS last_at
             FROM posts
             WHERE topic_id = $1 AND deleted_at IS NULL AND is_approved = TRUE
         )
         UPDATE topics t
         SET reply_count = GREATEST(agg.visible_cnt - 1, 0),
             first_post_id = COALESCE(agg.first_id, t.first_post_id),
             last_post_id = agg.last_id,
             last_post_at = COALESCE(agg.last_at, t.created_at),
             updated_at = NOW()
         FROM agg
         WHERE t.id = $1",
    )
    .bind(topic_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn recompute_board_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    board_id: i64,
) -> Result<(), DbError> {
    sqlx::query(
        "WITH t_agg AS (
             SELECT COUNT(*)::int AS topic_cnt
             FROM topics
             WHERE board_id = $1 AND deleted_at IS NULL AND is_approved = TRUE
         ),
         p_agg AS (
             SELECT COUNT(*)::int AS post_cnt,
                    (ARRAY_AGG(p.id ORDER BY p.created_at DESC, p.id DESC))[1] AS last_id
             FROM posts p
             JOIN topics t ON t.id = p.topic_id
             WHERE p.board_id = $1
               AND p.deleted_at IS NULL AND p.is_approved = TRUE
               AND t.deleted_at IS NULL AND t.is_approved = TRUE
         )
         UPDATE boards b
         SET topic_count = t_agg.topic_cnt,
             post_count = p_agg.post_cnt,
             last_post_id = p_agg.last_id
         FROM t_agg, p_agg
         WHERE b.id = $1",
    )
    .bind(board_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) fn format_to_str(format: BodyFormat) -> &'static str {
    match format {
        BodyFormat::Markdown => "markdown",
        BodyFormat::SmfBbcode => "smf_bbcode",
    }
}

pub(crate) fn render_and_plain(body_raw: &str, format: BodyFormat) -> (String, String) {
    let ctx = RenderContext::default();
    let out = match format {
        BodyFormat::Markdown => render_markdown(body_raw, &ctx),
        BodyFormat::SmfBbcode => render_bbcode(body_raw, &ctx, &[]),
    };
    (out.html, out.plain_text)
}

pub(crate) fn validate_ts_config(cfg: &str) -> Result<String, DbError> {
    let trimmed = cfg.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(DbError::InvalidInput(format!(
            "invalid search.ts_config: {cfg}"
        )));
    }
    Ok(trimmed.to_string())
}
