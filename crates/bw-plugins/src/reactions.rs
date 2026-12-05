//! First-party `bw-reactions` plugin: configurable post reactions (`Like`, `Helpful`, `Thanks`,
//! `Celebrate`, plus admin-managed custom reactions).

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use bw_core::plugin::{BoardwrightPlugin, PluginMetadata, PluginMigration, PluginPermissionDef};
use bw_core::rbac::{PermissionEffect, PermissionScope};
use bw_core::types::{PostId, UserId};
use bw_db::error::DbError;
use serde::Serialize;
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ReactionTypeRecord {
    pub reaction_key: String,
    pub emoji: String,
    pub label: String,
    pub sort_order: i32,
    pub is_enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PostReactionSummary {
    pub reaction_key: String,
    pub emoji: String,
    pub label: String,
    pub count: i64,
    pub reacted: bool,
}

pub struct ReactionsPlugin {
    pub pool: PgPool,
}

impl ReactionsPlugin {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl BoardwrightPlugin for ReactionsPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            id: "reactions",
            name: "Post Reactions",
            version: "1.0.0",
            description: "Configurable emoji/text post reactions (Like, Helpful, Thanks, Celebrate, and custom).",
            default_enabled: true,
        }
    }

    fn migrations(&self) -> Vec<PluginMigration> {
        vec![PluginMigration {
            version: 1,
            sql: "CREATE TABLE IF NOT EXISTS plg_reactions_types (
                reaction_key TEXT PRIMARY KEY,
                emoji        TEXT NOT NULL,
                label        TEXT NOT NULL,
                sort_order   INTEGER NOT NULL DEFAULT 0,
                is_enabled   BOOLEAN NOT NULL DEFAULT TRUE
            );
            CREATE TABLE IF NOT EXISTS plg_reactions_posts (
                post_id      BIGINT NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
                user_id      BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                reaction_key TEXT NOT NULL REFERENCES plg_reactions_types(reaction_key) ON DELETE CASCADE,
                created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                PRIMARY KEY (post_id, user_id, reaction_key)
            );",
        }]
    }

    fn permissions(&self) -> Vec<PluginPermissionDef> {
        vec![PluginPermissionDef {
            key: "reactions.toggle".to_string(),
            scope: PermissionScope::Board,
            description: "Add or remove reactions on posts".to_string(),
            default_member_effect: Some(PermissionEffect::Allow),
        }]
    }
}

pub struct ReactionsRepo;

impl ReactionsRepo {
    pub async fn list_enabled_types(pool: &PgPool) -> Result<Vec<ReactionTypeRecord>, DbError> {
        let rows = sqlx::query_as::<_, ReactionTypeRecord>(
            "SELECT reaction_key, emoji, label, sort_order, is_enabled
             FROM plg_reactions_types
             WHERE is_enabled = TRUE
             ORDER BY sort_order ASC, reaction_key ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn list_all_types(pool: &PgPool) -> Result<Vec<ReactionTypeRecord>, DbError> {
        let rows = sqlx::query_as::<_, ReactionTypeRecord>(
            "SELECT reaction_key, emoji, label, sort_order, is_enabled
             FROM plg_reactions_types
             ORDER BY sort_order ASC, reaction_key ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn upsert_type(
        pool: &PgPool,
        key: &str,
        emoji: &str,
        label: &str,
        sort_order: i32,
        is_enabled: bool,
    ) -> Result<(), DbError> {
        let clean_key = key.trim().to_ascii_lowercase();
        if clean_key.is_empty()
            || clean_key.len() > 32
            || !clean_key
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(DbError::InvalidInput(
                "Reaction key must match ^[a-z0-9_]{1,32}$".to_string(),
            ));
        }
        let clean_emoji: String = emoji.trim().chars().take(8).collect();
        let clean_label: String = label.trim().chars().take(40).collect();
        if clean_emoji.is_empty() || clean_label.is_empty() {
            return Err(DbError::InvalidInput(
                "Reaction emoji and label are required.".to_string(),
            ));
        }
        sqlx::query(
            "INSERT INTO plg_reactions_types (reaction_key, emoji, label, sort_order, is_enabled)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (reaction_key) DO UPDATE SET
                emoji = EXCLUDED.emoji,
                label = EXCLUDED.label,
                sort_order = EXCLUDED.sort_order,
                is_enabled = EXCLUDED.is_enabled",
        )
        .bind(clean_key)
        .bind(clean_emoji)
        .bind(clean_label)
        .bind(sort_order)
        .bind(is_enabled)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Toggles `reaction_key` on `post_id` for `user_id`; returns `(now_active, new_count)`.
    pub async fn toggle(
        pool: &PgPool,
        post_id: PostId,
        user_id: UserId,
        reaction_key: &str,
    ) -> Result<(bool, i64), DbError> {
        let enabled: Option<bool> = sqlx::query_scalar(
            "SELECT is_enabled FROM plg_reactions_types WHERE reaction_key = $1",
        )
        .bind(reaction_key.trim())
        .fetch_optional(pool)
        .await?;
        if enabled != Some(true) {
            return Err(DbError::InvalidInput(
                "Unknown or disabled reaction type.".to_string(),
            ));
        }

        let deleted = sqlx::query(
            "DELETE FROM plg_reactions_posts
             WHERE post_id = $1 AND user_id = $2 AND reaction_key = $3",
        )
        .bind(post_id.0)
        .bind(user_id.0)
        .bind(reaction_key.trim())
        .execute(pool)
        .await?
        .rows_affected();

        let now_active = if deleted > 0 {
            false
        } else {
            sqlx::query(
                "INSERT INTO plg_reactions_posts (post_id, user_id, reaction_key)
                 VALUES ($1, $2, $3)
                 ON CONFLICT DO NOTHING",
            )
            .bind(post_id.0)
            .bind(user_id.0)
            .bind(reaction_key.trim())
            .execute(pool)
            .await?;
            true
        };

        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM plg_reactions_posts WHERE post_id = $1 AND reaction_key = $2",
        )
        .bind(post_id.0)
        .bind(reaction_key.trim())
        .fetch_one(pool)
        .await?;
        Ok((now_active, count))
    }

    /// Batch-loads reaction counts + viewer-reacted flags for a page of posts in 2 tiny queries.
    pub async fn summaries_for_posts(
        pool: &PgPool,
        post_ids: &[PostId],
        viewer_id: Option<UserId>,
    ) -> Result<HashMap<PostId, Vec<PostReactionSummary>>, DbError> {
        if post_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let types = Self::list_enabled_types(pool).await?;
        if types.is_empty() {
            return Ok(HashMap::new());
        }
        let pids: Vec<i64> = post_ids.iter().map(|p| p.0).collect();

        let counts: Vec<(i64, String, i64)> = sqlx::query_as(
            "SELECT post_id, reaction_key, COUNT(*)::bigint
             FROM plg_reactions_posts
             WHERE post_id = ANY($1)
             GROUP BY post_id, reaction_key",
        )
        .bind(&pids)
        .fetch_all(pool)
        .await?;

        let mut count_map: HashMap<(i64, String), i64> = HashMap::new();
        for (pid, rk, c) in counts {
            count_map.insert((pid, rk), c);
        }

        let mut viewer_set: HashSet<(i64, String)> = HashSet::new();
        if let Some(uid) = viewer_id {
            let mine: Vec<(i64, String)> = sqlx::query_as(
                "SELECT post_id, reaction_key
                 FROM plg_reactions_posts
                 WHERE post_id = ANY($1) AND user_id = $2",
            )
            .bind(&pids)
            .bind(uid.0)
            .fetch_all(pool)
            .await?;
            for pair in mine {
                viewer_set.insert(pair);
            }
        }

        let mut out: HashMap<PostId, Vec<PostReactionSummary>> = HashMap::new();
        for &pid in post_ids {
            let list = types
                .iter()
                .map(|t| PostReactionSummary {
                    reaction_key: t.reaction_key.clone(),
                    emoji: t.emoji.clone(),
                    label: t.label.clone(),
                    count: count_map
                        .get(&(pid.0, t.reaction_key.clone()))
                        .copied()
                        .unwrap_or(0),
                    reacted: viewer_set.contains(&(pid.0, t.reaction_key.clone())),
                })
                .collect();
            out.insert(pid, list);
        }
        Ok(out)
    }
}
