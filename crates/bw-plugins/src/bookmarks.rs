//! First-party `bw-bookmarks` plugin: personal post bookmarks with strict board RBAC enforcement.

use std::collections::HashSet;

use async_trait::async_trait;
use bw_core::plugin::{BoardwrightPlugin, PluginMetadata, PluginMigration, PluginPermissionDef};
use bw_core::rbac::{PermissionEffect, PermissionScope};
use bw_core::types::{BoardId, PostId, UserId};
use bw_db::error::DbError;
use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct BookmarkItemRecord {
    pub post_id: i64,
    pub topic_id: i64,
    pub board_id: i64,
    pub board_name: String,
    pub topic_title: String,
    pub author_name_snapshot: String,
    pub note: String,
    pub created_at: DateTime<Utc>,
}

pub struct BookmarksPlugin {
    pub pool: PgPool,
}

impl BookmarksPlugin {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl BoardwrightPlugin for BookmarksPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            id: "bookmarks",
            name: "Personal Post Bookmarks",
            version: "1.0.0",
            description: "Save personal bookmarks on forum posts with permission-filtered profile tabs.",
            default_enabled: true,
        }
    }

    fn migrations(&self) -> Vec<PluginMigration> {
        vec![PluginMigration {
            version: 1,
            sql: "CREATE TABLE IF NOT EXISTS plg_bookmarks_items (
                user_id    BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                post_id    BIGINT NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
                note       TEXT NOT NULL DEFAULT '',
                created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                PRIMARY KEY (user_id, post_id)
            );
            CREATE INDEX IF NOT EXISTS idx_plg_bookmarks_user
                ON plg_bookmarks_items (user_id, created_at DESC)",
        }]
    }

    fn permissions(&self) -> Vec<PluginPermissionDef> {
        vec![PluginPermissionDef {
            key: "bookmarks.use".to_string(),
            scope: PermissionScope::Global,
            description: "Bookmark visible posts and manage personal bookmarks".to_string(),
            default_member_effect: Some(PermissionEffect::Allow),
        }]
    }

    fn templates(&self) -> Vec<(&'static str, &'static str)> {
        vec![(
            "pages/bookmarks.html",
            r#"{% extends "layouts/base.html" %}
{% block content %}
<nav class="bw-breadcrumbs" aria-label="Breadcrumb">
  <a href="{{ url_for('/') }}">{{ site.name }}</a>
  <span aria-hidden="true">›</span>
  <span>My Bookmarks</span>
</nav>
<section class="bw-panel" style="padding: 16px;">
  <h1 style="margin-top: 0; font-size: 1.1rem;">My Bookmarks</h1>
  {% if bookmarks | length == 0 -%}
    <p>You have no visible bookmarked posts.</p>
  {% else -%}
    {% for b in bookmarks -%}
    <div style="display: flex; justify-content: space-between; align-items: center; padding: 8px 0; border-bottom: 1px solid var(--bw-border-subtle);">
      <div>
        <a href="{{ b.post_url }}"><strong>{{ b.topic_title }}</strong></a>
        <span>in {{ b.board_name }} by {{ b.author_name }}</span>
        {% if b.note %}<br><small>Note: {{ b.note }}</small>{% endif %}
      </div>
      <form method="post" action="{{ url_for('/plugins/bookmarks/toggle') }}">
        <input type="hidden" name="_csrf" value="{{ csrf_token }}">
        <input type="hidden" name="post_id" value="{{ b.post_id }}">
        <input type="hidden" name="next" value="{{ url_for('/plugins/bookmarks') }}">
        <button class="bw-btn bw-btn--sm" type="submit">Remove</button>
      </form>
    </div>
    {% endfor -%}
  {% endif -%}
</section>
{% endblock %}"#,
        )]
    }
}

pub struct BookmarksRepo;

impl BookmarksRepo {
    pub async fn toggle_bookmark(
        pool: &PgPool,
        user_id: UserId,
        post_id: PostId,
        note: &str,
    ) -> Result<bool, DbError> {
        let existing: Option<i64> = sqlx::query_scalar(
            "SELECT post_id FROM plg_bookmarks_items WHERE user_id = $1 AND post_id = $2",
        )
        .bind(user_id.0)
        .bind(post_id.0)
        .fetch_optional(pool)
        .await?;
        if existing.is_some() {
            sqlx::query("DELETE FROM plg_bookmarks_items WHERE user_id = $1 AND post_id = $2")
                .bind(user_id.0)
                .bind(post_id.0)
                .execute(pool)
                .await?;
            Ok(false)
        } else {
            sqlx::query(
                "INSERT INTO plg_bookmarks_items (user_id, post_id, note)
                 VALUES ($1, $2, $3)",
            )
            .bind(user_id.0)
            .bind(post_id.0)
            .bind(note.trim())
            .execute(pool)
            .await?;
            Ok(true)
        }
    }

    pub async fn bookmarked_post_ids(
        pool: &PgPool,
        user_id: UserId,
        post_ids: &[PostId],
    ) -> Result<HashSet<PostId>, DbError> {
        if post_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let ids: Vec<i64> = post_ids.iter().map(|p| p.0).collect();
        let rows: Vec<i64> = sqlx::query_scalar(
            "SELECT post_id FROM plg_bookmarks_items
             WHERE user_id = $1 AND post_id = ANY($2)",
        )
        .bind(user_id.0)
        .bind(&ids)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().map(PostId).collect())
    }

    /// Always re-filters bookmarked posts against the viewer's current `allowed_boards` and visibility flags.
    pub async fn list_user_bookmarks(
        pool: &PgPool,
        user_id: UserId,
        allowed_boards: &[BoardId],
        limit: i64,
        offset: i64,
    ) -> Result<Vec<BookmarkItemRecord>, DbError> {
        if allowed_boards.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = allowed_boards.iter().map(|b| b.0).collect();
        let rows = sqlx::query_as::<_, BookmarkItemRecord>(
            "SELECT p.id AS post_id, p.topic_id, p.board_id, b.name AS board_name,
                    t.title AS topic_title, p.author_name_snapshot,
                    bm.note, bm.created_at
             FROM plg_bookmarks_items bm
             JOIN posts p ON p.id = bm.post_id
             JOIN topics t ON t.id = p.topic_id
             JOIN boards b ON b.id = p.board_id
             WHERE bm.user_id = $1
               AND p.board_id = ANY($2)
               AND p.deleted_at IS NULL AND p.is_approved = TRUE
               AND t.deleted_at IS NULL AND t.is_approved = TRUE
             ORDER BY bm.created_at DESC, p.id DESC
             LIMIT $3 OFFSET $4",
        )
        .bind(user_id.0)
        .bind(&ids)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }
}
