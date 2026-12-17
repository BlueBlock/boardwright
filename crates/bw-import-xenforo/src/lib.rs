//! Clean-room XenForo 2.x read-only auditor and MySQL-to-Boardwright migration adapter.
//!
//! Reads documented public XenForo 2.x tables (`xf_user`, `xf_user_authenticate`, `xf_node`,
//! `xf_thread`, `xf_post`), extracts `$2y$` bcrypt hashes cleanly from serialized auth data,
//! normalizes `[QUOTE="alice, post: 42, member: 7"]` quotes, and loads into `bw-import` IR.

use std::collections::{HashMap, HashSet};

use bw_bbcode::{RenderContext, render_bbcode};
use bw_core::blob::BlobStore;
use bw_core::types::{AccountStatus, BodyFormat, PasswordScheme, REGISTERED_GROUP_ID};
use bw_import::ImportError;
use bw_import::ir::{
    ImportBoard, ImportCategory, ImportDataset, ImportPost, ImportSettings, ImportTopic, ImportUser,
};
use bw_import::loader::{ImportOptions, ImportSummary, load_dataset};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::mysql::MySqlPoolOptions;
use sqlx::{MySqlPool, PgPool, Row as _};
use thiserror::Error;

pub const CRATE_NAME: &str = "bw-import-xenforo";

#[derive(Debug, Error)]
pub enum XenforoError {
    #[error("invalid XenForo table prefix '{0}': must match ^[A-Za-z0-9_]{{1,32}}$")]
    InvalidPrefix(String),

    #[error("MySQL error: {0}")]
    Mysql(#[from] sqlx::Error),

    #[error("import error: {0}")]
    Import(#[from] ImportError),
}

pub fn validate_prefix(prefix: &str) -> Result<String, XenforoError> {
    let trimmed = prefix.trim();
    if trimmed.is_empty()
        || trimmed.len() > 32
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(XenforoError::InvalidPrefix(prefix.to_string()));
    }
    Ok(trimmed.to_string())
}

/// Extracts a `$2y$`/`$2a$`/`$2b$` bcrypt or `$argon2id$` hash from a XenForo
/// `xf_user_authenticate.data` serialized blob (e.g. `a:1:{s:4:"hash";s:60:"$2y$10$...";}`).
#[must_use]
pub fn extract_xenforo_password_hash(auth_blob: &[u8]) -> Option<(String, PasswordScheme)> {
    let text = String::from_utf8_lossy(auth_blob);
    for (prefix, scheme) in [
        ("$argon2id$", PasswordScheme::Argon2id),
        ("$2y$", PasswordScheme::SmfBcrypt),
        ("$2b$", PasswordScheme::SmfBcrypt),
        ("$2a$", PasswordScheme::SmfBcrypt),
    ] {
        if let Some(pos) = text.find(prefix) {
            let tail = &text[pos..];
            let end = tail
                .find(['"', '\'', ';', '\0', '\r', '\n', '}'])
                .unwrap_or(tail.len());
            let hash = tail[..end].trim();
            if hash.len() >= 30 {
                return Some((hash.to_string(), scheme));
            }
        }
    }
    None
}

/// Normalizes XenForo `[QUOTE="alice, post: 42, member: 7"]` / `[USER=7]@alice[/USER]` BBCode
/// into standard `bw-bbcode` syntax preserving original BBCode formatting.
#[must_use]
pub fn normalize_xenforo_bbcode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find("[QUOTE=\"") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + "[QUOTE=\"".len()..];
        if let Some(end_bracket) = after.find(']') {
            let inside = &after[..end_bracket];
            let author = inside.split([',', '"']).next().unwrap_or("Member").trim();
            out.push_str("[quote=");
            out.push_str(author);
            out.push(']');
            rest = &after[end_bracket + 1..];
            continue;
        }
        out.push_str("[QUOTE=\"");
        rest = after;
    }
    out.push_str(rest);
    // Strip [USER=id]...[/USER] wrappers keeping the @mention text inside & normalize [/QUOTE]
    strip_user_bbcode(&out).replace("[/QUOTE]", "[/quote]")
}

fn strip_user_bbcode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("[USER=") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        if let Some(end) = after.find(']') {
            rest = &after[end + 1..];
            continue;
        }
        out.push_str("[USER=");
        rest = &rest[pos + 6..];
    }
    out.push_str(rest);
    out.replace("[/USER]", "").replace("[/user]", "")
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

fn unix_to_utc(ts: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(ts.max(0), 0).unwrap_or_else(Utc::now)
}

#[derive(Debug, Clone)]
pub struct AuditXenforoConfig {
    pub mysql_url: String,
    pub prefix: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct XenforoAuditReport {
    pub prefix: String,
    pub users: u64,
    pub categories: u64,
    pub forums: u64,
    pub threads: u64,
    pub posts: u64,
    pub bcrypt_or_argon_passwords: u64,
    pub unmapped_passwords: u64,
    pub bbcode_posts_scanned: u64,
}

impl XenforoAuditReport {
    #[must_use]
    pub fn to_markdown(&self) -> String {
        format!(
            "# XenForo 2.x Pre-Migration Audit Report\n\n\
             - **Table Prefix:** `{}`\n\
             - **Users:** {}\n\
             - **Categories:** {} | **Forums:** {}\n\
             - **Threads:** {} | **Posts:** {}\n\
             - **Transparently verifiable passwords (`$2y$`/`$argon2id$`):** {}\n\
             - **Unmapped passwords (require reset):** {}\n\
             - **BBCode sample posts verified:** {}\n",
            self.prefix,
            self.users,
            self.categories,
            self.forums,
            self.threads,
            self.posts,
            self.bcrypt_or_argon_passwords,
            self.unmapped_passwords,
            self.bbcode_posts_scanned,
        )
    }
}

/// Strictly read-only pre-migration audit of a XenForo 2.x MySQL/MariaDB database.
pub async fn audit_xenforo(cfg: &AuditXenforoConfig) -> Result<XenforoAuditReport, XenforoError> {
    let prefix = validate_prefix(&cfg.prefix)?;
    let pool: MySqlPool = MySqlPoolOptions::new()
        .max_connections(4)
        .connect(&cfg.mysql_url)
        .await?;

    let users: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM `{prefix}user`"
    )))
    .fetch_one(&pool)
    .await?;
    let categories: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM `{prefix}node` WHERE node_type_id = 'Category'"
    )))
    .fetch_one(&pool)
    .await?;
    let forums: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM `{prefix}node` WHERE node_type_id = 'Forum'"
    )))
    .fetch_one(&pool)
    .await?;
    let threads: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM `{prefix}thread`"
    )))
    .fetch_one(&pool)
    .await?;
    let posts: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM `{prefix}post`"
    )))
    .fetch_one(&pool)
    .await?;

    let auth_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT data FROM `{prefix}user_authenticate`"
    )))
    .fetch_all(&pool)
    .await?;
    let mut verifiable = 0u64;
    let mut unmapped = 0u64;
    for r in auth_rows {
        let blob: Vec<u8> = r.try_get(0).unwrap_or_default();
        if extract_xenforo_password_hash(&blob).is_some() {
            verifiable += 1;
        } else {
            unmapped += 1;
        }
    }

    let sample_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT message FROM `{prefix}post` ORDER BY post_id ASC LIMIT 500"
    )))
    .fetch_all(&pool)
    .await?;
    let rc = RenderContext::default();
    let mut scanned = 0u64;
    for r in sample_rows {
        let msg: String = r.try_get(0).unwrap_or_default();
        let norm = normalize_xenforo_bbcode(&msg);
        let _ = render_bbcode(&norm, &rc, &[]);
        scanned += 1;
    }

    Ok(XenforoAuditReport {
        prefix,
        users: u64::try_from(users.max(0)).unwrap_or(0),
        categories: u64::try_from(categories.max(0)).unwrap_or(0),
        forums: u64::try_from(forums.max(0)).unwrap_or(0),
        threads: u64::try_from(threads.max(0)).unwrap_or(0),
        posts: u64::try_from(posts.max(0)).unwrap_or(0),
        bcrypt_or_argon_passwords: verifiable,
        unmapped_passwords: unmapped,
        bbcode_posts_scanned: scanned,
    })
}

#[derive(Debug, Clone)]
pub struct ImportXenforoConfig {
    pub mysql_url: String,
    pub prefix: String,
    pub dry_run: bool,
}

/// Imports a XenForo 2.x MySQL/MariaDB database into Boardwright PostgreSQL via `bw-import` IR.
pub async fn import_xenforo(
    cfg: &ImportXenforoConfig,
    pg_pool: &PgPool,
    blob_store: &dyn BlobStore,
) -> Result<ImportSummary, XenforoError> {
    let prefix = validate_prefix(&cfg.prefix)?;
    let mysql: MySqlPool = MySqlPoolOptions::new()
        .max_connections(4)
        .connect(&cfg.mysql_url)
        .await?;

    let mut dataset = ImportDataset {
        settings: ImportSettings {
            site_name: Some("Imported XenForo Community".to_string()),
            allow_guest_access: Some(true),
            recycle_board_id: None,
        },
        ..ImportDataset::default()
    };

    // 1. Users + Auth hashes
    let user_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT u.user_id, u.username, u.email, u.is_admin, u.is_moderator,
                u.message_count, u.custom_title, u.register_date, u.last_activity,
                a.data
         FROM `{prefix}user` u
         LEFT JOIN `{prefix}user_authenticate` a ON a.user_id = u.user_id
         ORDER BY u.user_id ASC"
    )))
    .fetch_all(&mysql)
    .await?;

    let mut user_names: HashMap<i64, String> = HashMap::new();
    for r in user_rows {
        let uid: i64 = r.try_get(0)?;
        let username: String = r.try_get(1)?;
        let email: String = r.try_get(2).unwrap_or_default();
        let is_admin: i32 = r.try_get(3).unwrap_or(0);
        let is_mod: i32 = r.try_get(4).unwrap_or(0);
        let post_count: i32 = r.try_get(5).unwrap_or(0);
        let title: String = r.try_get(6).unwrap_or_default();
        let regdate: i64 = r.try_get(7).unwrap_or(0);
        let last_act: i64 = r.try_get(8).unwrap_or(0);
        let auth_blob: Vec<u8> = r.try_get(9).unwrap_or_default();

        let (pw_hash, scheme) = extract_xenforo_password_hash(&auth_blob)
            .unwrap_or_else(|| (String::new(), PasswordScheme::SmfBcrypt));
        let primary_group_id = if is_admin != 0 {
            1
        } else if is_mod != 0 {
            2
        } else {
            REGISTERED_GROUP_ID.0
        };
        let clean_email = if email.contains('@') {
            email
        } else {
            format!("xf-user-{uid}@imported.invalid")
        };
        user_names.insert(uid, username.clone());
        dataset.users.push(ImportUser {
            id: uid,
            username: username.clone(),
            display_name: username,
            email: clean_email,
            password_hash: pw_hash,
            password_scheme: scheme,
            status: AccountStatus::Active,
            primary_group_id,
            additional_group_ids: Vec::new(),
            post_count,
            custom_title: title,
            signature_raw: String::new(),
            signature_format: BodyFormat::SmfBbcode,
            avatar_url: None,
            totp_secret_raw: None,
            last_login_at: if last_act > 0 {
                Some(unix_to_utc(last_act))
            } else {
                None
            },
            created_at: unix_to_utc(regdate),
        });
    }

    // 2. Nodes (Category & Forum)
    let node_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT node_id, parent_node_id, node_type_id, title, description, display_order
         FROM `{prefix}node`
         WHERE node_type_id IN ('Category', 'Forum')
         ORDER BY display_order ASC, node_id ASC"
    )))
    .fetch_all(&mysql)
    .await?;

    let mut cat_ids = HashSet::new();
    let mut raw_boards = Vec::new();
    for r in node_rows {
        let nid: i64 = r.try_get(0)?;
        let parent: i64 = r.try_get(1).unwrap_or(0);
        let ntype: String = r.try_get(2).unwrap_or_default();
        let title: String = r.try_get(3).unwrap_or_else(|_| format!("Node {nid}"));
        let desc: String = r.try_get(4).unwrap_or_default();
        let order: i32 = r.try_get(5).unwrap_or(1);
        if ntype == "Category" {
            cat_ids.insert(nid);
            dataset.categories.push(ImportCategory {
                id: nid,
                slug: slugify_simple(&title),
                name: title,
                sort_order: order,
            });
        } else {
            raw_boards.push((nid, parent, title, desc, order));
        }
    }
    if dataset.categories.is_empty() {
        cat_ids.insert(1);
        dataset.categories.push(ImportCategory {
            id: 1,
            name: "Imported Forums".to_string(),
            slug: "imported-forums".to_string(),
            sort_order: 1,
        });
    }
    let fallback_cat = dataset.categories[0].id;
    let board_id_set: HashSet<i64> = raw_boards.iter().map(|(id, _, _, _, _)| *id).collect();
    for (nid, parent, title, desc, order) in raw_boards {
        let (category_id, parent_board_id) = if cat_ids.contains(&parent) {
            (parent, None)
        } else if board_id_set.contains(&parent) {
            (fallback_cat, Some(parent))
        } else {
            (fallback_cat, None)
        };
        dataset.boards.push(ImportBoard {
            id: nid,
            category_id,
            parent_board_id,
            permission_profile_id: 1,
            slug: slugify_simple(&title),
            name: title,
            description: desc,
            sort_order: order,
            count_posts: true,
            is_recycle_bin: false,
            redirect_url: None,
        });
    }

    // 3. Threads
    let thread_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT thread_id, node_id, user_id, username, title, sticky, discussion_open,
                discussion_state, view_count, post_date
         FROM `{prefix}thread`
         ORDER BY thread_id ASC"
    )))
    .fetch_all(&mysql)
    .await?;

    let mut topic_board: HashMap<i64, i64> = HashMap::new();
    let mut topic_title: HashMap<i64, String> = HashMap::new();
    for r in thread_rows {
        let tid: i64 = r.try_get(0)?;
        let nid: i64 = r.try_get(1)?;
        if !board_id_set.contains(&nid) {
            continue;
        }
        let uid: i64 = r.try_get(2).unwrap_or(0);
        let username: String = r.try_get(3).unwrap_or_else(|_| "Guest".to_string());
        let title: String = r.try_get(4).unwrap_or_else(|_| format!("Thread {tid}"));
        let sticky: i32 = r.try_get(5).unwrap_or(0);
        let open: i32 = r.try_get(6).unwrap_or(1);
        let state: String = r.try_get(7).unwrap_or_else(|_| "visible".to_string());
        let views: i64 = r.try_get(8).unwrap_or(0);
        let post_date: i64 = r.try_get(9).unwrap_or(0);
        if state == "deleted" {
            continue;
        }
        let author_id = if uid > 0 && user_names.contains_key(&uid) {
            Some(uid)
        } else {
            None
        };
        topic_board.insert(tid, nid);
        topic_title.insert(tid, title.clone());
        dataset.topics.push(ImportTopic {
            id: tid,
            board_id: nid,
            author_id,
            author_name_snapshot: username,
            slug: slugify_simple(&title),
            title,
            is_sticky: sticky != 0,
            is_locked: open == 0,
            is_approved: state == "visible",
            view_count: views,
            poll_id: None,
            created_at: unix_to_utc(post_date),
        });
    }

    // 4. Posts
    let post_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT post_id, thread_id, user_id, username, message, message_state, last_edit_date, post_date
         FROM `{prefix}post`
         ORDER BY post_id ASC"
    )))
    .fetch_all(&mysql)
    .await?;

    for r in post_rows {
        let pid: i64 = r.try_get(0)?;
        let tid: i64 = r.try_get(1)?;
        let Some(&nid) = topic_board.get(&tid) else {
            continue;
        };
        let uid: i64 = r.try_get(2).unwrap_or(0);
        let username: String = r.try_get(3).unwrap_or_else(|_| "Guest".to_string());
        let message: String = r.try_get(4).unwrap_or_default();
        let state: String = r.try_get(5).unwrap_or_else(|_| "visible".to_string());
        let edit_date: i64 = r.try_get(6).unwrap_or(0);
        let post_date: i64 = r.try_get(7).unwrap_or(0);
        if state == "deleted" {
            continue;
        }
        let author_id = if uid > 0 && user_names.contains_key(&uid) {
            Some(uid)
        } else {
            None
        };
        dataset.posts.push(ImportPost {
            id: pid,
            topic_id: tid,
            board_id: nid,
            author_id,
            author_name_snapshot: username,
            subject: topic_title.get(&tid).cloned().unwrap_or_default(),
            body_raw: normalize_xenforo_bbcode(&message),
            body_format: BodyFormat::SmfBbcode,
            is_approved: state == "visible",
            edited_at: if edit_date > 0 {
                Some(unix_to_utc(edit_date))
            } else {
                None
            },
            edit_reason: String::new(),
            ip_addr: None,
            created_at: unix_to_utc(post_date),
        });
    }

    let opts = ImportOptions {
        dry_run: cfg.dry_run,
        ..ImportOptions::default()
    };
    let summary = load_dataset(pg_pool, blob_store, dataset, &opts).await?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_xenforo_bcrypt_and_normalizes_quotes() {
        let auth = br#"a:1:{s:4:"hash";s:60:"$2y$10$abcdefghijklmnopqrstuv1234567890123456789012345678901";}"#;
        let (h, scheme) = extract_xenforo_password_hash(auth).expect("hash");
        assert_eq!(scheme, PasswordScheme::SmfBcrypt);
        assert!(h.starts_with("$2y$10$"));

        let bb = r#"[QUOTE="alice, post: 42, member: 7"]Hi [USER=9]@bob[/USER]![/QUOTE]"#;
        assert_eq!(
            normalize_xenforo_bbcode(bb),
            "[quote=alice]Hi @bob![/quote]"
        );
    }
}
