//! Pluggable Search Backend (`PostgresSearch` default + optional `Meilisearch` HTTP adapter).
//!
//! Preserves strict `allowed_boards` RBAC filtering on every query and automatically falls
//! back to PostgreSQL FTS if an optional external Meilisearch daemon is unreachable.

use bw_core::search::ParsedSearchQuery;
use bw_core::types::{BoardId, PostId};
use bw_db::forum::SearchHitRecord;
use bw_db::v14::AdvancedSearchRepo;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::config::SearchConfig;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeiliPostDoc {
    pub id: i64,
    pub topic_id: i64,
    pub board_id: i64,
    pub board_slug: String,
    pub author_id: Option<i64>,
    pub author_username: String,
    pub author_name: String,
    pub topic_title: String,
    pub topic_slug: String,
    pub subject: String,
    pub body_raw: String,
    pub is_solved: bool,
    pub has_attachment: bool,
    pub tags: Vec<String>,
    pub created_ts: i64,
}

/// Runs a structured search using the configured backend (`meilisearch` if enabled and healthy,
/// otherwise falling back transparently to PostgreSQL FTS).
pub async fn execute_structured_search(
    pool: &PgPool,
    cfg: &SearchConfig,
    allowed_boards: &[BoardId],
    parsed: &ParsedSearchQuery,
    ts_config: &str,
    limit: i64,
    offset: i64,
) -> Result<Vec<SearchHitRecord>, bw_db::error::DbError> {
    if allowed_boards.is_empty() || !parsed.has_any_criteria() {
        return Ok(Vec::new());
    }
    if cfg.backend.eq_ignore_ascii_case("meilisearch")
        && !cfg.meilisearch_url.trim().is_empty()
        && parsed.min_rating.is_none()
    {
        match search_meilisearch(cfg, allowed_boards, parsed, limit, offset).await {
            Ok(hits) => return Ok(hits),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "Meilisearch query failed; falling back to PostgreSQL FTS"
                );
            }
        }
    }
    AdvancedSearchRepo::search_posts_structured(
        pool,
        allowed_boards,
        parsed,
        ts_config,
        limit,
        offset,
    )
    .await
}

/// Builds a strict Meilisearch filter expression guaranteeing RBAC `board_id IN [...]` isolation.
#[must_use]
pub fn build_meili_filter(allowed_boards: &[BoardId], q: &ParsedSearchQuery) -> String {
    let board_csv = allowed_boards
        .iter()
        .map(|b| b.0.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let mut clauses = vec![format!("board_id IN [{board_csv}]")];
    if let Some(ref author) = q.author {
        clauses.push(format!(
            "author_username = \"{}\"",
            escape_meili_str(author)
        ));
    }
    if let Some(ref bslug) = q.board_slug {
        clauses.push(format!("board_slug = \"{}\"", escape_meili_str(bslug)));
    }
    if let Some(ref tag) = q.tag_slug {
        clauses.push(format!("tags = \"{}\"", escape_meili_str(tag)));
    }
    if q.only_solved {
        clauses.push("is_solved = true".to_string());
    }
    if q.has_attachment {
        clauses.push("has_attachment = true".to_string());
    }
    if let Some(after) = q.after {
        clauses.push(format!("created_ts >= {}", after.timestamp()));
    }
    if let Some(before) = q.before {
        clauses.push(format!("created_ts <= {}", before.timestamp()));
    }
    clauses.join(" AND ")
}

fn escape_meili_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

async fn search_meilisearch(
    cfg: &SearchConfig,
    allowed_boards: &[BoardId],
    q: &ParsedSearchQuery,
    limit: i64,
    offset: i64,
) -> Result<Vec<SearchHitRecord>, String> {
    let base = cfg.meilisearch_url.trim_end_matches('/');
    let idx = if cfg.meilisearch_index.trim().is_empty() {
        "boardwright_posts"
    } else {
        cfg.meilisearch_index.trim()
    };
    let endpoint = format!("{base}/indexes/{idx}/search");
    let filter = build_meili_filter(allowed_boards, q);
    let mut payload = serde_json::json!({
        "q": q.text_terms,
        "filter": filter,
        "limit": limit.clamp(1, 100),
        "offset": offset.max(0),
        "attributesToCrop": ["body_raw"],
        "cropLength": 36,
    });
    if q.in_title_only {
        payload["attributesToSearchOn"] = serde_json::json!(["topic_title", "subject"]);
    }

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .map_err(|e| e.to_string())?;
    let payload_bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
    let mut req = client
        .post(&endpoint)
        .header("content-type", "application/json")
        .body(payload_bytes);
    if !cfg.meilisearch_api_key.trim().is_empty() {
        req = req.bearer_auth(cfg.meilisearch_api_key.trim());
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("Meilisearch HTTP {}", resp.status()));
    }
    let raw_bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    let body: serde_json::Value = serde_json::from_slice(&raw_bytes).map_err(|e| e.to_string())?;
    let Some(arr) = body.get("hits").and_then(|h| h.as_array()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(arr.len());
    for h in arr {
        let post_id = h.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
        if post_id <= 0 {
            continue;
        }
        let created_ts = h.get("created_ts").and_then(|v| v.as_i64()).unwrap_or(0);
        let snippet = h
            .get("_formatted")
            .and_then(|f| f.get("body_raw"))
            .and_then(|v| v.as_str())
            .or_else(|| h.get("body_raw").and_then(|v| v.as_str()))
            .unwrap_or("")
            .chars()
            .take(260)
            .collect();
        out.push(SearchHitRecord {
            post_id,
            topic_id: h.get("topic_id").and_then(|v| v.as_i64()).unwrap_or(0),
            board_id: h.get("board_id").and_then(|v| v.as_i64()).unwrap_or(0),
            author_id: h.get("author_id").and_then(|v| v.as_i64()),
            author_name_snapshot: h
                .get("author_name")
                .and_then(|v| v.as_str())
                .unwrap_or("Member")
                .to_string(),
            topic_title: h
                .get("topic_title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            topic_slug: h
                .get("topic_slug")
                .and_then(|v| v.as_str())
                .unwrap_or("topic")
                .to_string(),
            subject: h
                .get("subject")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            snippet,
            rank: 1.0,
            created_at: DateTime::from_timestamp(created_ts, 0).unwrap_or_else(Utc::now),
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct MeiliSyncRow {
    id: i64,
    topic_id: i64,
    board_id: i64,
    board_slug: String,
    author_id: Option<i64>,
    author_username: String,
    author_name: String,
    topic_title: String,
    topic_slug: String,
    subject: String,
    body_raw: String,
    visible: bool,
    is_solved: bool,
    has_attachment: bool,
    created_at: DateTime<Utc>,
}

/// Upserts a single post document into Meilisearch (called by background worker `"search.upsert_post"`).
pub async fn sync_post_to_meilisearch(
    pool: &PgPool,
    cfg: &SearchConfig,
    post_id: PostId,
) -> Result<(), String> {
    if !cfg.backend.eq_ignore_ascii_case("meilisearch") || cfg.meilisearch_url.trim().is_empty() {
        return Ok(());
    }
    let row: Option<MeiliSyncRow> = sqlx::query_as(
        "SELECT p.id, p.topic_id, p.board_id, b.slug AS board_slug, p.author_id,
                COALESCE(lower(u.username), '') AS author_username,
                p.author_name_snapshot AS author_name,
                t.title AS topic_title, t.slug AS topic_slug, p.subject, p.body_raw,
                (p.is_approved AND p.deleted_at IS NULL AND t.is_approved AND t.deleted_at IS NULL) AS visible,
                (t.solution_post_id IS NOT NULL) AS is_solved,
                EXISTS (SELECT 1 FROM attachments a WHERE a.post_id = p.id) AS has_attachment,
                p.created_at
         FROM posts p
         JOIN topics t ON t.id = p.topic_id
         JOIN boards b ON b.id = p.board_id
         LEFT JOIN users u ON u.id = p.author_id
         WHERE p.id = $1",
    )
    .bind(post_id.0)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;

    let base = cfg.meilisearch_url.trim_end_matches('/');
    let idx = if cfg.meilisearch_index.trim().is_empty() {
        "boardwright_posts"
    } else {
        cfg.meilisearch_index.trim()
    };
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .map_err(|e| e.to_string())?;

    match row {
        Some(r) if r.visible => {
            let tags: Vec<String> = sqlx::query_scalar(
                "SELECT tg.slug FROM topic_tag_links ttl JOIN topic_tags tg ON tg.id = ttl.tag_id WHERE ttl.topic_id = $1",
            )
            .bind(r.topic_id)
            .fetch_all(pool)
            .await
            .unwrap_or_default();
            let doc = MeiliPostDoc {
                id: r.id,
                topic_id: r.topic_id,
                board_id: r.board_id,
                board_slug: r.board_slug,
                author_id: r.author_id,
                author_username: r.author_username,
                author_name: r.author_name,
                topic_title: r.topic_title,
                topic_slug: r.topic_slug,
                subject: r.subject,
                body_raw: r.body_raw,
                is_solved: r.is_solved,
                has_attachment: r.has_attachment,
                tags,
                created_ts: r.created_at.timestamp(),
            };
            let body_bytes = serde_json::to_vec(&vec![doc]).map_err(|e| e.to_string())?;
            let mut req = client
                .post(format!("{base}/indexes/{idx}/documents?primaryKey=id"))
                .header("content-type", "application/json")
                .body(body_bytes);
            if !cfg.meilisearch_api_key.trim().is_empty() {
                req = req.bearer_auth(cfg.meilisearch_api_key.trim());
            }
            let resp = req.send().await.map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("Meilisearch upsert HTTP {}", resp.status()));
            }
            Ok(())
        }
        _ => {
            let mut req = client.delete(format!("{base}/indexes/{idx}/documents/{}", post_id.0));
            if !cfg.meilisearch_api_key.trim().is_empty() {
                req = req.bearer_auth(cfg.meilisearch_api_key.trim());
            }
            let _ = req.send().await;
            Ok(())
        }
    }
}

/// Streams all approved, non-deleted posts to Meilisearch in 500-post batches (`boardwright maintain reindex-search`).
pub async fn reindex_all_to_meilisearch(
    pool: &PgPool,
    cfg: &SearchConfig,
) -> Result<usize, String> {
    if cfg.meilisearch_url.trim().is_empty() {
        return Err("search.meilisearch_url is empty".to_string());
    }
    let base = cfg.meilisearch_url.trim_end_matches('/');
    let idx = if cfg.meilisearch_index.trim().is_empty() {
        "boardwright_posts"
    } else {
        cfg.meilisearch_index.trim()
    };
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;

    // Configure filterable attributes so RBAC board_id IN [...] filters work immediately.
    let filter_attrs_bytes = serde_json::to_vec(&serde_json::json!([
        "board_id",
        "board_slug",
        "author_username",
        "tags",
        "is_solved",
        "has_attachment",
        "created_ts"
    ]))
    .map_err(|e| e.to_string())?;
    let mut set_req = client
        .put(format!(
            "{base}/indexes/{idx}/settings/filterable-attributes"
        ))
        .header("content-type", "application/json")
        .body(filter_attrs_bytes);
    if !cfg.meilisearch_api_key.trim().is_empty() {
        set_req = set_req.bearer_auth(cfg.meilisearch_api_key.trim());
    }
    let _ = set_req.send().await;

    let mut last_id = 0i64;
    let mut total = 0usize;
    loop {
        let rows: Vec<MeiliSyncRow> = sqlx::query_as(
            "SELECT p.id, p.topic_id, p.board_id, b.slug AS board_slug, p.author_id,
                    COALESCE(lower(u.username), '') AS author_username,
                    p.author_name_snapshot AS author_name,
                    t.title AS topic_title, t.slug AS topic_slug, p.subject, p.body_raw,
                    TRUE AS visible,
                    (t.solution_post_id IS NOT NULL) AS is_solved,
                    EXISTS (SELECT 1 FROM attachments a WHERE a.post_id = p.id) AS has_attachment,
                    p.created_at
             FROM posts p
             JOIN topics t ON t.id = p.topic_id
             JOIN boards b ON b.id = p.board_id
             LEFT JOIN users u ON u.id = p.author_id
             WHERE p.id > $1
               AND p.is_approved = TRUE AND p.deleted_at IS NULL
               AND t.is_approved = TRUE AND t.deleted_at IS NULL
             ORDER BY p.id ASC
             LIMIT 500",
        )
        .bind(last_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;

        if rows.is_empty() {
            break;
        }
        let mut docs = Vec::with_capacity(rows.len());
        for r in rows {
            last_id = r.id;
            docs.push(MeiliPostDoc {
                id: r.id,
                topic_id: r.topic_id,
                board_id: r.board_id,
                board_slug: r.board_slug,
                author_id: r.author_id,
                author_username: r.author_username,
                author_name: r.author_name,
                topic_title: r.topic_title,
                topic_slug: r.topic_slug,
                subject: r.subject,
                body_raw: r.body_raw,
                is_solved: r.is_solved,
                has_attachment: r.has_attachment,
                tags: Vec::new(),
                created_ts: r.created_at.timestamp(),
            });
        }
        total += docs.len();
        let batch_bytes = serde_json::to_vec(&docs).map_err(|e| e.to_string())?;
        let mut req = client
            .post(format!("{base}/indexes/{idx}/documents?primaryKey=id"))
            .header("content-type", "application/json")
            .body(batch_bytes);
        if !cfg.meilisearch_api_key.trim().is_empty() {
            req = req.bearer_auth(cfg.meilisearch_api_key.trim());
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("Meilisearch batch upsert HTTP {}", resp.status()));
        }
    }
    Ok(total)
}
