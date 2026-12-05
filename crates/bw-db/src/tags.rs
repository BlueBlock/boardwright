//! Optional freeform Topic Tags (`topic_tags`, `topic_tag_links`) with strict RBAC filtering.

use std::collections::HashMap;

use bw_core::types::{BoardId, TopicId};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TagRecord {
    pub id: i64,
    pub slug: String,
    pub name: String,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TaggedTopicRow {
    pub topic_id: i64,
    pub topic_title: String,
    pub topic_slug: String,
    pub board_id: i64,
    pub board_name: String,
    pub board_slug: String,
    pub author_name_snapshot: String,
    pub reply_count: i32,
    pub last_post_at: DateTime<Utc>,
}

pub struct TagRepo;

impl TagRepo {
    /// Parses a comma-separated tag list into up to 5 sanitized `(slug, name)` pairs.
    #[must_use]
    pub fn parse_tag_input(raw: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for part in raw.split(',') {
            let trimmed = part.trim().trim_start_matches('#').trim();
            if trimmed.is_empty() {
                continue;
            }
            let slug: String = trimmed
                .to_ascii_lowercase()
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c
                    } else if c == ' ' || c == '_' || c == '-' {
                        '-'
                    } else {
                        '\0'
                    }
                })
                .filter(|&c| c != '\0')
                .collect();
            let slug = slug
                .split('-')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("-");
            if slug.len() < 2 || slug.len() > 24 {
                continue;
            }
            if seen.insert(slug.clone()) {
                let name: String = trimmed.chars().take(24).collect();
                out.push((slug, name));
                if out.len() >= 5 {
                    break;
                }
            }
        }
        out
    }

    pub async fn sync_topic_tags(
        pool: &PgPool,
        topic_id: TopicId,
        raw_tags: &str,
    ) -> Result<Vec<TagRecord>, DbError> {
        let parsed = Self::parse_tag_input(raw_tags);
        let mut tx = pool.begin().await?;
        sqlx::query("DELETE FROM topic_tag_links WHERE topic_id = $1")
            .bind(topic_id.0)
            .execute(&mut *tx)
            .await?;

        let mut tags = Vec::with_capacity(parsed.len());
        for (slug, name) in parsed {
            let tag = sqlx::query_as::<_, TagRecord>(
                "INSERT INTO topic_tags (slug, name)
                 VALUES ($1, $2)
                 ON CONFLICT (slug) DO UPDATE SET slug = topic_tags.slug
                 RETURNING id, slug, name",
            )
            .bind(&slug)
            .bind(&name)
            .fetch_one(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO topic_tag_links (topic_id, tag_id)
                 VALUES ($1, $2)
                 ON CONFLICT DO NOTHING",
            )
            .bind(topic_id.0)
            .bind(tag.id)
            .execute(&mut *tx)
            .await?;
            tags.push(tag);
        }
        tx.commit().await?;
        Ok(tags)
    }

    pub async fn list_for_topic(
        pool: &PgPool,
        topic_id: TopicId,
    ) -> Result<Vec<TagRecord>, DbError> {
        let rows = sqlx::query_as::<_, TagRecord>(
            "SELECT t.id, t.slug, t.name
             FROM topic_tags t
             JOIN topic_tag_links l ON l.tag_id = t.id
             WHERE l.topic_id = $1
             ORDER BY t.slug ASC",
        )
        .bind(topic_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn list_for_topics(
        pool: &PgPool,
        topic_ids: &[i64],
    ) -> Result<HashMap<i64, Vec<TagRecord>>, DbError> {
        if topic_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(i64, i64, String, String)> = sqlx::query_as(
            "SELECT l.topic_id, t.id, t.slug, t.name
             FROM topic_tag_links l
             JOIN topic_tags t ON t.id = l.tag_id
             WHERE l.topic_id = ANY($1)
             ORDER BY t.slug ASC",
        )
        .bind(topic_ids)
        .fetch_all(pool)
        .await?;
        let mut map: HashMap<i64, Vec<TagRecord>> = HashMap::new();
        for (tid, id, slug, name) in rows {
            map.entry(tid)
                .or_default()
                .push(TagRecord { id, slug, name });
        }
        Ok(map)
    }

    pub async fn find_by_slug(pool: &PgPool, slug: &str) -> Result<Option<TagRecord>, DbError> {
        let row =
            sqlx::query_as::<_, TagRecord>("SELECT id, slug, name FROM topic_tags WHERE slug = $1")
                .bind(slug.trim().to_ascii_lowercase())
                .fetch_optional(pool)
                .await?;
        Ok(row)
    }

    /// Lists visible topics carrying `tag_id`, strictly filtered by `allowed_boards` RBAC set!
    pub async fn list_topics_by_tag_rbac(
        pool: &PgPool,
        tag_id: i64,
        allowed_boards: &[BoardId],
        limit: i64,
    ) -> Result<Vec<TaggedTopicRow>, DbError> {
        if allowed_boards.is_empty() {
            return Ok(Vec::new());
        }
        let bids: Vec<i64> = allowed_boards.iter().map(|b| b.0).collect();
        let rows = sqlx::query_as::<_, TaggedTopicRow>(
            "SELECT t.id AS topic_id, t.title AS topic_title, t.slug AS topic_slug,
                    b.id AS board_id, b.name AS board_name, b.slug AS board_slug,
                    t.author_name_snapshot, t.reply_count, t.last_post_at
             FROM topic_tag_links l
             JOIN topics t ON t.id = l.topic_id
             JOIN boards b ON b.id = t.board_id
             WHERE l.tag_id = $1
               AND t.board_id = ANY($2)
               AND t.is_approved = TRUE
               AND t.deleted_at IS NULL
             ORDER BY t.last_post_at DESC, t.id DESC
             LIMIT $3",
        )
        .bind(tag_id)
        .bind(&bids)
        .bind(limit)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }
}
