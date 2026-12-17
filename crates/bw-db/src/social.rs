//! PostgreSQL repositories for social & discovery features:
//! `user_ignores`, `topic_prefixes`, `watched` topics/boards, `notifications`, and `user_feed_tokens`.

use std::collections::HashMap;

use bw_core::types::{BoardId, TopicId, UserId};
use chrono::{DateTime, Utc};
use rand::RngCore as _;
use rand::rngs::OsRng;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use sqlx::{FromRow, PgPool};

use crate::error::DbError;
use crate::users::{USER_SELECT_COLS, UserRecord};

#[derive(Debug, Clone, FromRow)]
pub struct IgnoredUserInfo {
    pub ignored_user_id: i64,
    pub username: String,
    pub display_name: String,
    pub collapse_quotes: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct TopicPrefixRecord {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub css_class: String,
    pub badge_color: Option<String>,
    pub sort_order: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopicWatchMode {
    Normal,
    Notify,
    Unwatch,
    Hide,
}

#[derive(Debug, Clone, FromRow)]
pub struct WatchedTopicSummary {
    pub topic_id: i64,
    pub board_id: i64,
    pub title: String,
    pub slug: String,
    pub notify_mode: String,
    pub last_post_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WatchedBoardSummary {
    pub board_id: i64,
    pub name: String,
    pub slug: String,
    pub notify_mode: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct NotificationRecord {
    pub id: i64,
    pub user_id: i64,
    pub kind: String,
    pub actor_id: Option<i64>,
    pub actor_name: Option<String>,
    pub target_type: String,
    pub target_id: i64,
    pub payload: Value,
    pub is_read: bool,
    pub created_at: DateTime<Utc>,
}

pub struct IgnoreRepo;

impl IgnoreRepo {
    pub async fn ignore_user(
        pool: &PgPool,
        user_id: UserId,
        ignored_user_id: UserId,
        collapse_quotes: bool,
    ) -> Result<(), DbError> {
        if user_id == ignored_user_id {
            return Err(DbError::InvalidInput(
                "You cannot ignore yourself.".to_string(),
            ));
        }
        sqlx::query(
            "INSERT INTO user_ignores (user_id, ignored_user_id, collapse_quotes)
             VALUES ($1, $2, $3)
             ON CONFLICT (user_id, ignored_user_id) DO UPDATE
             SET collapse_quotes = EXCLUDED.collapse_quotes",
        )
        .bind(user_id.0)
        .bind(ignored_user_id.0)
        .bind(collapse_quotes)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn unignore_user(
        pool: &PgPool,
        user_id: UserId,
        ignored_user_id: UserId,
    ) -> Result<(), DbError> {
        sqlx::query("DELETE FROM user_ignores WHERE user_id = $1 AND ignored_user_id = $2")
            .bind(user_id.0)
            .bind(ignored_user_id.0)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn toggle_ignore(
        pool: &PgPool,
        user_id: UserId,
        ignored_user_id: UserId,
    ) -> Result<bool, DbError> {
        if user_id == ignored_user_id {
            return Err(DbError::InvalidInput(
                "You cannot ignore yourself.".to_string(),
            ));
        }
        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT ignored_user_id FROM user_ignores WHERE user_id = $1 AND ignored_user_id = $2",
        )
        .bind(user_id.0)
        .bind(ignored_user_id.0)
        .fetch_optional(pool)
        .await?;
        if exists.is_some() {
            Self::unignore_user(pool, user_id, ignored_user_id).await?;
            Ok(false)
        } else {
            Self::ignore_user(pool, user_id, ignored_user_id, true).await?;
            Ok(true)
        }
    }

    pub async fn list_ignored_users(
        pool: &PgPool,
        user_id: UserId,
    ) -> Result<Vec<IgnoredUserInfo>, DbError> {
        let rows = sqlx::query_as::<_, IgnoredUserInfo>(
            "SELECT ui.ignored_user_id, u.username, u.display_name, ui.collapse_quotes
             FROM user_ignores ui
             JOIN users u ON u.id = ui.ignored_user_id
             WHERE ui.user_id = $1
             ORDER BY u.display_name ASC",
        )
        .bind(user_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Returns map of ignored `UserId -> (username, display_name, collapse_quotes)`.
    pub async fn get_ignored_map(
        pool: &PgPool,
        user_id: UserId,
    ) -> Result<HashMap<UserId, (String, String, bool)>, DbError> {
        let rows = Self::list_ignored_users(pool, user_id).await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                (
                    UserId(r.ignored_user_id),
                    (r.username, r.display_name, r.collapse_quotes),
                )
            })
            .collect())
    }
}

pub struct PrefixRepo;

impl PrefixRepo {
    pub async fn list_all_prefixes(pool: &PgPool) -> Result<Vec<TopicPrefixRecord>, DbError> {
        let rows = sqlx::query_as::<_, TopicPrefixRecord>(
            "SELECT id, name, slug, css_class, badge_color, sort_order
             FROM topic_prefixes
             ORDER BY sort_order ASC, id ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn list_board_prefixes(
        pool: &PgPool,
        board_id: BoardId,
    ) -> Result<Vec<TopicPrefixRecord>, DbError> {
        let rows = sqlx::query_as::<_, TopicPrefixRecord>(
            "SELECT tp.id, tp.name, tp.slug, tp.css_class, tp.badge_color, tp.sort_order
             FROM topic_prefixes tp
             JOIN board_topic_prefixes btp ON btp.prefix_id = tp.id
             WHERE btp.board_id = $1
             ORDER BY tp.sort_order ASC, tp.id ASC",
        )
        .bind(board_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn create_prefix(
        pool: &PgPool,
        name: &str,
        slug: &str,
        css_class: &str,
        badge_color: Option<&str>,
        sort_order: i32,
    ) -> Result<TopicPrefixRecord, DbError> {
        let clean_name = name.trim();
        let clean_slug = slug.trim();
        if clean_name.is_empty() || clean_slug.is_empty() {
            return Err(DbError::InvalidInput(
                "Prefix name and slug cannot be empty.".to_string(),
            ));
        }
        let rec = sqlx::query_as::<_, TopicPrefixRecord>(
            "INSERT INTO topic_prefixes (name, slug, css_class, badge_color, sort_order)
             VALUES ($1, $2, $3, $4, $5)
             RETURNING id, name, slug, css_class, badge_color, sort_order",
        )
        .bind(clean_name)
        .bind(clean_slug)
        .bind(css_class.trim())
        .bind(badge_color.map(str::trim).filter(|s| !s.is_empty()))
        .bind(sort_order)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn delete_prefix(pool: &PgPool, prefix_id: i64) -> Result<(), DbError> {
        sqlx::query("DELETE FROM topic_prefixes WHERE id = $1")
            .bind(prefix_id)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn set_board_prefixes(
        pool: &PgPool,
        board_id: BoardId,
        prefix_ids: &[i64],
    ) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("DELETE FROM board_topic_prefixes WHERE board_id = $1")
            .bind(board_id.0)
            .execute(&mut *tx)
            .await?;
        for &pid in prefix_ids {
            sqlx::query(
                "INSERT INTO board_topic_prefixes (board_id, prefix_id)
                 VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(board_id.0)
            .bind(pid)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn is_prefix_allowed_on_board(
        pool: &PgPool,
        board_id: BoardId,
        prefix_id: i64,
    ) -> Result<bool, DbError> {
        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT prefix_id FROM board_topic_prefixes WHERE board_id = $1 AND prefix_id = $2",
        )
        .bind(board_id.0)
        .bind(prefix_id)
        .fetch_optional(pool)
        .await?;
        Ok(exists.is_some())
    }
}

pub struct WatchRepo;

impl WatchRepo {
    pub async fn set_topic_watch_mode(
        pool: &PgPool,
        user_id: UserId,
        topic_id: TopicId,
        mode: TopicWatchMode,
    ) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        match mode {
            TopicWatchMode::Normal => {
                sqlx::query("DELETE FROM topic_subscriptions WHERE user_id = $1 AND topic_id = $2")
                    .bind(user_id.0)
                    .bind(topic_id.0)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query(
                    "UPDATE topic_read_state
                     SET is_unwatched = FALSE, is_hidden = FALSE, updated_at = NOW()
                     WHERE user_id = $1 AND topic_id = $2",
                )
                .bind(user_id.0)
                .bind(topic_id.0)
                .execute(&mut *tx)
                .await?;
            }
            TopicWatchMode::Notify => {
                sqlx::query(
                    "INSERT INTO topic_subscriptions (user_id, topic_id, notify_mode)
                     VALUES ($1, $2, 'in_app')
                     ON CONFLICT (user_id, topic_id) DO UPDATE SET notify_mode = 'in_app'",
                )
                .bind(user_id.0)
                .bind(topic_id.0)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE topic_read_state
                     SET is_unwatched = FALSE, is_hidden = FALSE, updated_at = NOW()
                     WHERE user_id = $1 AND topic_id = $2",
                )
                .bind(user_id.0)
                .bind(topic_id.0)
                .execute(&mut *tx)
                .await?;
            }
            TopicWatchMode::Unwatch | TopicWatchMode::Hide => {
                let hide = mode == TopicWatchMode::Hide;
                sqlx::query("DELETE FROM topic_subscriptions WHERE user_id = $1 AND topic_id = $2")
                    .bind(user_id.0)
                    .bind(topic_id.0)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query(
                    "INSERT INTO topic_read_state (user_id, topic_id, last_read_post_id, is_unwatched, is_hidden)
                     VALUES ($1, $2, 0, TRUE, $3)
                     ON CONFLICT (user_id, topic_id) DO UPDATE
                     SET is_unwatched = TRUE, is_hidden = $3, updated_at = NOW()",
                )
                .bind(user_id.0)
                .bind(topic_id.0)
                .bind(hide)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn get_topic_watch_mode(
        pool: &PgPool,
        user_id: UserId,
        topic_id: TopicId,
    ) -> Result<TopicWatchMode, DbError> {
        let sub: Option<String> = sqlx::query_scalar(
            "SELECT notify_mode FROM topic_subscriptions WHERE user_id = $1 AND topic_id = $2",
        )
        .bind(user_id.0)
        .bind(topic_id.0)
        .fetch_optional(pool)
        .await?;
        if sub.is_some() {
            return Ok(TopicWatchMode::Notify);
        }
        let state: Option<(bool, bool)> = sqlx::query_as(
            "SELECT is_unwatched, is_hidden FROM topic_read_state WHERE user_id = $1 AND topic_id = $2",
        )
        .bind(user_id.0)
        .bind(topic_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(match state {
            Some((_, true)) => TopicWatchMode::Hide,
            Some((true, false)) => TopicWatchMode::Unwatch,
            _ => TopicWatchMode::Normal,
        })
    }

    pub async fn toggle_board_subscription(
        pool: &PgPool,
        user_id: UserId,
        board_id: BoardId,
    ) -> Result<bool, DbError> {
        let exists: Option<String> = sqlx::query_scalar(
            "SELECT notify_mode FROM board_subscriptions WHERE user_id = $1 AND board_id = $2",
        )
        .bind(user_id.0)
        .bind(board_id.0)
        .fetch_optional(pool)
        .await?;
        if exists.is_some() {
            sqlx::query("DELETE FROM board_subscriptions WHERE user_id = $1 AND board_id = $2")
                .bind(user_id.0)
                .bind(board_id.0)
                .execute(pool)
                .await?;
            Ok(false)
        } else {
            sqlx::query(
                "INSERT INTO board_subscriptions (user_id, board_id, notify_mode)
                 VALUES ($1, $2, 'in_app') ON CONFLICT DO NOTHING",
            )
            .bind(user_id.0)
            .bind(board_id.0)
            .execute(pool)
            .await?;
            Ok(true)
        }
    }

    pub async fn is_board_subscribed(
        pool: &PgPool,
        user_id: UserId,
        board_id: BoardId,
    ) -> Result<bool, DbError> {
        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT 1::bigint FROM board_subscriptions WHERE user_id = $1 AND board_id = $2",
        )
        .bind(user_id.0)
        .bind(board_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(exists.is_some())
    }

    pub async fn list_watched(
        pool: &PgPool,
        user_id: UserId,
        allowed_boards: &[BoardId],
    ) -> Result<(Vec<WatchedTopicSummary>, Vec<WatchedBoardSummary>), DbError> {
        if allowed_boards.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let ids: Vec<i64> = allowed_boards.iter().map(|b| b.0).collect();

        let topics_fut = sqlx::query_as::<_, WatchedTopicSummary>(
            "SELECT t.id AS topic_id, t.board_id, t.title, t.slug, ts.notify_mode, t.last_post_at
             FROM topic_subscriptions ts
             JOIN topics t ON t.id = ts.topic_id
             WHERE ts.user_id = $1
               AND t.board_id = ANY($2)
               AND t.deleted_at IS NULL AND t.is_approved = TRUE
             ORDER BY t.last_post_at DESC",
        )
        .bind(user_id.0)
        .bind(&ids)
        .fetch_all(pool);

        let boards_fut = sqlx::query_as::<_, WatchedBoardSummary>(
            "SELECT b.id AS board_id, b.name, b.slug, bs.notify_mode
             FROM board_subscriptions bs
             JOIN boards b ON b.id = bs.board_id
             WHERE bs.user_id = $1 AND b.id = ANY($2)
             ORDER BY b.sort_order ASC, b.id ASC",
        )
        .bind(user_id.0)
        .bind(&ids)
        .fetch_all(pool);

        let (topics, boards) = tokio::try_join!(topics_fut, boards_fut)?;
        Ok((topics, boards))
    }

    pub async fn list_topic_subscribers_for_notify(
        pool: &PgPool,
        topic_id: TopicId,
        exclude_user_id: UserId,
    ) -> Result<Vec<UserId>, DbError> {
        let rows: Vec<i64> = sqlx::query_scalar(
            "SELECT user_id FROM topic_subscriptions
             WHERE topic_id = $1 AND user_id <> $2",
        )
        .bind(topic_id.0)
        .bind(exclude_user_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().map(UserId).collect())
    }

    pub async fn list_board_subscribers_for_notify(
        pool: &PgPool,
        board_id: BoardId,
        exclude_user_id: UserId,
    ) -> Result<Vec<UserId>, DbError> {
        let rows: Vec<i64> = sqlx::query_scalar(
            "SELECT user_id FROM board_subscriptions
             WHERE board_id = $1 AND user_id <> $2",
        )
        .bind(board_id.0)
        .bind(exclude_user_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().map(UserId).collect())
    }
}

pub struct NotificationRepo;

impl NotificationRepo {
    /// Creates an in-app notification, suppressing self-notifications and ignored-actor notifications.
    pub async fn create_notification(
        pool: &PgPool,
        recipient_id: UserId,
        kind: &str,
        actor_id: Option<UserId>,
        target_type: &str,
        target_id: i64,
        payload: Value,
    ) -> Result<bool, DbError> {
        if let Some(actor) = actor_id {
            if actor == recipient_id {
                return Ok(false);
            }
            let ignored: Option<i64> = sqlx::query_scalar(
                "SELECT 1::bigint FROM user_ignores WHERE user_id = $1 AND ignored_user_id = $2",
            )
            .bind(recipient_id.0)
            .bind(actor.0)
            .fetch_optional(pool)
            .await?;
            if ignored.is_some() {
                return Ok(false);
            }
        }

        sqlx::query(
            "INSERT INTO notifications (user_id, kind, actor_id, target_type, target_id, payload)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(recipient_id.0)
        .bind(kind)
        .bind(actor_id.map(|u| u.0))
        .bind(target_type)
        .bind(target_id)
        .bind(payload)
        .execute(pool)
        .await?;
        Ok(true)
    }

    pub async fn unread_count(pool: &PgPool, user_id: UserId) -> Result<i64, DbError> {
        let cnt: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM notifications WHERE user_id = $1 AND is_read = FALSE",
        )
        .bind(user_id.0)
        .fetch_one(pool)
        .await?;
        Ok(cnt)
    }

    pub async fn list_notifications(
        pool: &PgPool,
        user_id: UserId,
        limit: i64,
    ) -> Result<Vec<NotificationRecord>, DbError> {
        let rows = sqlx::query_as::<_, NotificationRecord>(
            "SELECT n.id, n.user_id, n.kind, n.actor_id, u.display_name AS actor_name,
                    n.target_type, n.target_id, n.payload, n.is_read, n.created_at
             FROM notifications n
             LEFT JOIN users u ON u.id = n.actor_id
             WHERE n.user_id = $1
             ORDER BY n.created_at DESC, n.id DESC
             LIMIT $2",
        )
        .bind(user_id.0)
        .bind(limit.clamp(1, 100))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn mark_read(
        pool: &PgPool,
        user_id: UserId,
        notification_id: i64,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE notifications SET is_read = TRUE WHERE id = $1 AND user_id = $2")
            .bind(notification_id)
            .bind(user_id.0)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn mark_all_read(pool: &PgPool, user_id: UserId) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE notifications SET is_read = TRUE WHERE user_id = $1 AND is_read = FALSE",
        )
        .bind(user_id.0)
        .execute(pool)
        .await?;
        Ok(())
    }
}

pub struct FeedTokenRepo;

impl FeedTokenRepo {
    pub async fn rotate_token(pool: &PgPool, user_id: UserId) -> Result<String, DbError> {
        let mut raw_bytes = [0u8; 32];
        OsRng.fill_bytes(&mut raw_bytes);
        let raw = hex::encode(raw_bytes);
        let mut hasher = Sha256::new();
        hasher.update(raw.as_bytes());
        let hash = hasher.finalize().to_vec();

        sqlx::query(
            "INSERT INTO user_feed_tokens (user_id, token_hash)
             VALUES ($1, $2)
             ON CONFLICT (user_id) DO UPDATE
             SET token_hash = EXCLUDED.token_hash, created_at = NOW(), last_used_at = NULL",
        )
        .bind(user_id.0)
        .bind(hash)
        .execute(pool)
        .await?;
        Ok(raw)
    }

    pub async fn revoke_token(pool: &PgPool, user_id: UserId) -> Result<(), DbError> {
        sqlx::query("DELETE FROM user_feed_tokens WHERE user_id = $1")
            .bind(user_id.0)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn resolve_user_by_token(
        pool: &PgPool,
        raw_token: &str,
    ) -> Result<Option<UserRecord>, DbError> {
        let trimmed = raw_token.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let mut hasher = Sha256::new();
        hasher.update(trimmed.as_bytes());
        let hash = hasher.finalize().to_vec();

        let user_id: Option<i64> = sqlx::query_scalar(
            "UPDATE user_feed_tokens
             SET last_used_at = NOW()
             WHERE token_hash = $1
             RETURNING user_id",
        )
        .bind(hash)
        .fetch_optional(pool)
        .await?;

        let Some(uid) = user_id else {
            return Ok(None);
        };
        let sql = format!("SELECT {USER_SELECT_COLS} FROM users WHERE id = $1");
        let rec = sqlx::query_as::<_, UserRecord>(sqlx::AssertSqlSafe(sql))
            .bind(uid)
            .fetch_optional(pool)
            .await?;
        Ok(rec)
    }
}
