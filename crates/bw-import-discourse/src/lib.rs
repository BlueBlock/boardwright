//! Clean-room Discourse PostgreSQL read-only auditor and migration adapter.
//!
//! Reads documented public Discourse PostgreSQL tables (`users`, `user_emails`, `categories`,
//! `topics`, `posts`) and maps them into Boardwright's source-agnostic `bw-import` IR while
//! preserving Markdown posts verbatim (`BodyFormat::Markdown`).

use std::collections::{HashMap, HashSet};

use bw_core::blob::BlobStore;
use bw_core::types::{AccountStatus, BodyFormat, PasswordScheme, REGISTERED_GROUP_ID};
use bw_import::ImportError;
use bw_import::ir::{
    ImportBoard, ImportCategory, ImportDataset, ImportPost, ImportSettings, ImportTopic, ImportUser,
};
use bw_import::loader::{ImportOptions, ImportSummary, load_dataset};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Row as _};
use thiserror::Error;

pub const CRATE_NAME: &str = "bw-import-discourse";

#[derive(Debug, Error)]
pub enum DiscourseError {
    #[error("PostgreSQL error: {0}")]
    Postgres(#[from] sqlx::Error),

    #[error("import error: {0}")]
    Import(#[from] ImportError),
}

/// Normalizes Discourse `[quote="alice, post:42, topic:10"]` blocks into clean Markdown blockquotes
/// while keeping all other Markdown syntax verbatim.
#[must_use]
pub fn normalize_discourse_markdown(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_quote = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("[quote=\"") {
            let author = rest.split(['"', ',']).next().unwrap_or("Member").trim();
            out.push_str(&format!("> **{author} wrote:**\n"));
            in_quote = true;
            continue;
        }
        if trimmed.eq_ignore_ascii_case("[/quote]") {
            in_quote = false;
            out.push('\n');
            continue;
        }
        if in_quote {
            out.push_str("> ");
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim_end_matches('\n').to_string()
}

fn slugify_simple(s: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "board".to_string()
    } else {
        trimmed
    }
}

#[derive(Debug, Clone)]
pub struct AuditDiscourseConfig {
    pub source_pg_url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscourseAuditReport {
    pub users: u64,
    pub categories: u64,
    pub topics: u64,
    pub posts: u64,
    pub uploads: u64,
    pub notes: Vec<String>,
}

impl DiscourseAuditReport {
    #[must_use]
    pub fn to_markdown(&self) -> String {
        format!(
            "# Discourse Pre-Migration Audit Report\n\n\
             - **Users (human, id > 0):** {}\n\
             - **Categories (mapped to Boardwright boards):** {}\n\
             - **Topics (regular, non-deleted):** {}\n\
             - **Posts (regular, non-deleted):** {}\n\
             - **Uploads:** {}\n\n\
             ## Notes\n{}\n",
            self.users,
            self.categories,
            self.topics,
            self.posts,
            self.uploads,
            self.notes
                .iter()
                .map(|n| format!("- {n}"))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }
}

/// Strictly read-only pre-migration audit of a Discourse PostgreSQL database.
pub async fn audit_discourse(
    cfg: &AuditDiscourseConfig,
) -> Result<DiscourseAuditReport, DiscourseError> {
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&cfg.source_pg_url)
        .await?;

    let users: i64 = sqlx::query_scalar("SELECT COUNT(*)::bigint FROM users WHERE id > 0")
        .fetch_one(&pool)
        .await?;
    let categories: i64 = sqlx::query_scalar("SELECT COUNT(*)::bigint FROM categories")
        .fetch_one(&pool)
        .await?;
    let topics: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint FROM topics WHERE archetype = 'regular' AND deleted_at IS NULL",
    )
    .fetch_one(&pool)
    .await?;
    let posts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint FROM posts WHERE deleted_at IS NULL AND post_type = 1",
    )
    .fetch_one(&pool)
    .await?;
    let uploads: i64 = sqlx::query_scalar("SELECT COUNT(*)::bigint FROM uploads")
        .fetch_one(&pool)
        .await
        .unwrap_or(0);

    Ok(DiscourseAuditReport {
        users: u64::try_from(users.max(0)).unwrap_or(0),
        categories: u64::try_from(categories.max(0)).unwrap_or(0),
        topics: u64::try_from(topics.max(0)).unwrap_or(0),
        posts: u64::try_from(posts.max(0)).unwrap_or(0),
        uploads: u64::try_from(uploads.max(0)).unwrap_or(0),
        notes: vec![
            "Discourse uses PBKDF2-HMAC-SHA256 password hashes; users should trigger password reset after cutover.".to_string(),
            "Posts are preserved as native Markdown (BodyFormat::Markdown) with Discourse [quote] blocks converted cleanly to Markdown blockquotes.".to_string(),
        ],
    })
}

#[derive(Debug, Clone)]
pub struct ImportDiscourseConfig {
    pub source_pg_url: String,
    pub dry_run: bool,
}

/// Imports a Discourse PostgreSQL database into Boardwright PostgreSQL via `bw-import` IR.
pub async fn import_discourse(
    cfg: &ImportDiscourseConfig,
    target_pg: &PgPool,
    blob_store: &dyn BlobStore,
) -> Result<ImportSummary, DiscourseError> {
    let src = PgPoolOptions::new()
        .max_connections(4)
        .connect(&cfg.source_pg_url)
        .await?;

    let mut dataset = ImportDataset {
        settings: ImportSettings {
            site_name: Some("Imported Discourse Community".to_string()),
            allow_guest_access: Some(true),
            recycle_board_id: None,
        },
        ..ImportDataset::default()
    };

    dataset.categories.push(ImportCategory {
        id: 1,
        name: "Community Boards".to_string(),
        slug: "community-boards".to_string(),
        sort_order: 1,
    });

    // 1. Users (id > 0 excludes system/-1/-2)
    let user_rows = sqlx::query(
        "SELECT u.id::bigint, u.username, COALESCE(u.name, u.username),
                COALESCE(ue.email, ''), u.admin, u.moderator, COALESCE(u.title, ''),
                u.active, u.last_seen_at, u.created_at
         FROM users u
         LEFT JOIN user_emails ue ON ue.user_id = u.id AND ue.primary = TRUE
         WHERE u.id > 0
         ORDER BY u.id ASC",
    )
    .fetch_all(&src)
    .await?;

    let mut user_names: HashMap<i64, String> = HashMap::new();
    for r in user_rows {
        let id: i64 = r.try_get(0)?;
        let username: String = r.try_get(1)?;
        let display_name: String = r.try_get(2).unwrap_or_else(|_| username.clone());
        let email: String = r.try_get(3).unwrap_or_default();
        let is_admin: bool = r.try_get(4).unwrap_or(false);
        let is_mod: bool = r.try_get(5).unwrap_or(false);
        let title: String = r.try_get(6).unwrap_or_default();
        let active: bool = r.try_get(7).unwrap_or(true);
        let last_seen: Option<DateTime<Utc>> = r.try_get(8).ok().flatten();
        let created_at: DateTime<Utc> = r.try_get(9).unwrap_or_else(|_| Utc::now());

        let primary_group_id = if is_admin {
            1
        } else if is_mod {
            2
        } else {
            REGISTERED_GROUP_ID.0
        };
        let clean_email = if email.contains('@') {
            email
        } else {
            format!("discourse-user-{id}@imported.invalid")
        };
        user_names.insert(id, display_name.clone());
        dataset.users.push(ImportUser {
            id,
            username,
            display_name,
            email: clean_email,
            password_hash: String::new(),
            password_scheme: PasswordScheme::Argon2id,
            status: if active {
                AccountStatus::Active
            } else {
                AccountStatus::PendingApproval
            },
            primary_group_id,
            additional_group_ids: Vec::new(),
            post_count: 0,
            custom_title: title,
            signature_raw: String::new(),
            signature_format: BodyFormat::Markdown,
            avatar_url: None,
            totp_secret_raw: None,
            last_login_at: last_seen,
            created_at,
        });
    }

    // 2. Categories -> Boardwright Boards (preserving parent_category_id as sub-boards)
    let cat_rows = sqlx::query(
        "SELECT id::bigint, parent_category_id::bigint, name, slug,
                COALESCE(description, ''), COALESCE(position, 0)
         FROM categories
         ORDER BY COALESCE(position, 0) ASC, id ASC",
    )
    .fetch_all(&src)
    .await?;

    let mut board_ids = HashSet::new();
    let mut raw_boards = Vec::new();
    for r in cat_rows {
        let id: i64 = r.try_get(0)?;
        let parent: Option<i64> = r.try_get(1).ok().flatten();
        let name: String = r.try_get(2).unwrap_or_else(|_| format!("Category {id}"));
        let slug: String = r.try_get(3).unwrap_or_else(|_| slugify_simple(&name));
        let desc: String = r.try_get(4).unwrap_or_default();
        let pos: i32 = r.try_get(5).unwrap_or(0);
        board_ids.insert(id);
        raw_boards.push((id, parent, name, slug, desc, pos));
    }
    for (id, parent, name, slug, desc, pos) in raw_boards {
        let parent_board_id = parent.filter(|pid| board_ids.contains(pid));
        dataset.boards.push(ImportBoard {
            id,
            category_id: 1,
            parent_board_id,
            permission_profile_id: 1,
            name,
            slug: slugify_simple(&slug),
            description: desc,
            sort_order: pos,
            count_posts: true,
            is_recycle_bin: false,
            redirect_url: None,
        });
    }

    // 3. Regular Topics
    let topic_rows = sqlx::query(
        "SELECT id::bigint, category_id::bigint, user_id::bigint, title, slug,
                pinned_at IS NOT NULL, closed, visible, COALESCE(views, 0)::bigint, created_at
         FROM topics
         WHERE archetype = 'regular' AND deleted_at IS NULL
         ORDER BY id ASC",
    )
    .fetch_all(&src)
    .await?;

    let mut topic_board_map: HashMap<i64, i64> = HashMap::new();
    let mut topic_title_map: HashMap<i64, String> = HashMap::new();
    for r in topic_rows {
        let id: i64 = r.try_get(0)?;
        let cat_id: Option<i64> = r.try_get(1).ok().flatten();
        let Some(bid) = cat_id.filter(|c| board_ids.contains(c)) else {
            continue;
        };
        let uid: Option<i64> = r
            .try_get(2)
            .ok()
            .flatten()
            .filter(|u| user_names.contains_key(u));
        let title: String = r.try_get(3).unwrap_or_else(|_| format!("Topic {id}"));
        let slug: String = r.try_get(4).unwrap_or_else(|_| slugify_simple(&title));
        let sticky: bool = r.try_get(5).unwrap_or(false);
        let locked: bool = r.try_get(6).unwrap_or(false);
        let visible: bool = r.try_get(7).unwrap_or(true);
        let views: i64 = r.try_get(8).unwrap_or(0);
        let created_at: DateTime<Utc> = r.try_get(9).unwrap_or_else(|_| Utc::now());

        let author_name = uid
            .and_then(|u| user_names.get(&u).cloned())
            .unwrap_or_else(|| "Member".to_string());
        topic_board_map.insert(id, bid);
        topic_title_map.insert(id, title.clone());
        dataset.topics.push(ImportTopic {
            id,
            board_id: bid,
            author_id: uid,
            author_name_snapshot: author_name,
            title,
            slug: slugify_simple(&slug),
            is_sticky: sticky,
            is_locked: locked,
            is_approved: visible,
            view_count: views,
            poll_id: None,
            created_at,
        });
    }

    // 4. Posts (preserving native Markdown)
    let post_rows = sqlx::query(
        "SELECT id::bigint, topic_id::bigint, user_id::bigint, raw,
                hidden, COALESCE(edit_reason, ''), updated_at, created_at
         FROM posts
         WHERE deleted_at IS NULL AND post_type = 1
         ORDER BY id ASC",
    )
    .fetch_all(&src)
    .await?;

    for r in post_rows {
        let id: i64 = r.try_get(0)?;
        let tid: i64 = r.try_get(1)?;
        let Some(&bid) = topic_board_map.get(&tid) else {
            continue;
        };
        let uid: Option<i64> = r
            .try_get(2)
            .ok()
            .flatten()
            .filter(|u| user_names.contains_key(u));
        let raw_md: String = r.try_get(3).unwrap_or_default();
        let hidden: bool = r.try_get(4).unwrap_or(false);
        let edit_reason: String = r.try_get(5).unwrap_or_default();
        let updated_at: Option<DateTime<Utc>> = r.try_get(6).ok().flatten();
        let created_at: DateTime<Utc> = r.try_get(7).unwrap_or_else(|_| Utc::now());

        let author_name = uid
            .and_then(|u| user_names.get(&u).cloned())
            .unwrap_or_else(|| "Member".to_string());
        let subject = topic_title_map.get(&tid).cloned().unwrap_or_default();
        dataset.posts.push(ImportPost {
            id,
            topic_id: tid,
            board_id: bid,
            author_id: uid,
            author_name_snapshot: author_name,
            subject,
            body_raw: normalize_discourse_markdown(&raw_md),
            body_format: BodyFormat::Markdown,
            is_approved: !hidden,
            edited_at: updated_at.filter(|&u| u > created_at),
            edit_reason,
            ip_addr: None,
            created_at,
        });
    }

    let opts = ImportOptions {
        dry_run: cfg.dry_run,
        ..ImportOptions::default()
    };
    let summary = load_dataset(target_pg, blob_store, dataset, &opts).await?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_discourse_quotes_keeping_markdown() {
        let md = "[quote=\"alice, post:4, topic:99\"]\nUse **PostgreSQL** FTS.\n[/quote]\nAgreed!";
        let out = normalize_discourse_markdown(md);
        assert!(out.contains("> **alice wrote:**"));
        assert!(out.contains("> Use **PostgreSQL** FTS."));
        assert!(out.contains("Agreed!"));
    }
}
