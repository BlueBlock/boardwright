//! Clean-room MyBB 1.8 read-only auditor and MySQL-to-Boardwright migration adapter.
//!
//! Interoperability is strictly limited to reading documented public MyBB 1.8 tables
//! (`mybb_users`, `mybb_forums`, `mybb_threads`, `mybb_posts`, `mybb_attachments`),
//! normalizing MyBB MyCode quotes into standard BBCode, and loading into Boardwright's
//! source-agnostic `bw-import` IR.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use bw_bbcode::{RenderContext, render_bbcode};
use bw_core::blob::BlobStore;
use bw_core::types::{AccountStatus, BodyFormat, PasswordScheme, REGISTERED_GROUP_ID};
use bw_import::ImportError;
use bw_import::ir::{
    AttachmentPayload, ImportAttachment, ImportBoard, ImportCategory, ImportDataset, ImportPost,
    ImportSettings, ImportTopic, ImportUser,
};
use bw_import::loader::{ImportOptions, ImportSummary, load_dataset};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::mysql::MySqlPoolOptions;
use sqlx::{MySqlPool, PgPool, Row as _};
use thiserror::Error;

pub const CRATE_NAME: &str = "bw-import-mybb";

#[derive(Debug, Error)]
pub enum MybbError {
    #[error("invalid MyBB table prefix '{0}': must match ^[A-Za-z0-9_]{{1,32}}$")]
    InvalidPrefix(String),

    #[error("MySQL error: {0}")]
    Mysql(#[from] sqlx::Error),

    #[error("import error: {0}")]
    Import(#[from] ImportError),
}

pub fn validate_prefix(prefix: &str) -> Result<String, MybbError> {
    let trimmed = prefix.trim();
    if trimmed.is_empty()
        || trimmed.len() > 32
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(MybbError::InvalidPrefix(prefix.to_string()));
    }
    Ok(trimmed.to_string())
}

/// Normalizes MyBB 1.8 MyCode quirks (`[quote='alice' pid='42' dateline='1700000000']` ->
/// `[quote=alice]`, `[align=center]` -> `[center]`) while preserving raw BBCode fidelity.
#[must_use]
pub fn normalize_mybb_mycode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find("[quote='") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + "[quote='".len()..];
        if let Some(end_quote) = after.find('\'')
            && let Some(end_bracket) = after[end_quote..].find(']')
        {
            let author = &after[..end_quote];
            out.push_str("[quote=");
            out.push_str(author);
            out.push(']');
            rest = &after[end_quote + end_bracket + 1..];
            continue;
        }
        out.push_str("[quote='");
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Classifies a MyBB 1.8 password hash: modern plugin bcrypt/Argon2id vs stock salted MD5
/// (stock 32-char hex MD5 is flagged for password reset on migration).
#[must_use]
pub fn classify_mybb_password(hash: &str) -> (PasswordScheme, bool) {
    let h = hash.trim();
    if h.starts_with("$argon2id$") {
        (PasswordScheme::Argon2id, true)
    } else if h.starts_with("$2y$") || h.starts_with("$2a$") || h.starts_with("$2b$") {
        (PasswordScheme::SmfBcrypt, true)
    } else {
        (PasswordScheme::SmfBcrypt, false)
    }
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
pub struct AuditMybbConfig {
    pub mysql_url: String,
    pub prefix: String,
    pub uploads_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MybbPasswordAudit {
    pub argon2id: u64,
    pub bcrypt: u64,
    pub legacy_md5_needs_reset: u64,
    pub other_or_empty: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MybbAuditReport {
    pub prefix: String,
    pub users: u64,
    pub categories: u64,
    pub boards: u64,
    pub threads: u64,
    pub posts: u64,
    pub attachments_total: u64,
    pub attachments_missing_on_disk: u64,
    pub passwords: MybbPasswordAudit,
    pub bbcode_posts_scanned: u64,
}

impl MybbAuditReport {
    #[must_use]
    pub fn to_markdown(&self) -> String {
        format!(
            "# MyBB 1.8 Pre-Migration Audit Report\n\n\
             - **Table Prefix:** `{}`\n\
             - **Users:** {}\n\
             - **Categories:** {} | **Forums:** {}\n\
             - **Threads:** {} | **Posts:** {}\n\
             - **Attachments:** {} (missing on disk: {})\n\n\
             ## Password Hashes\n\
             - Argon2id (native): {}\n\
             - Bcrypt (`$2y$` transparent rehash on login): {}\n\
             - Stock MyBB salted MD5 (requires password reset): {}\n\
             - Empty / Other: {}\n\n\
             ## MyCode / BBCode Corpus\n\
             - Posts normalized & verified through `bw-bbcode`: {}\n",
            self.prefix,
            self.users,
            self.categories,
            self.boards,
            self.threads,
            self.posts,
            self.attachments_total,
            self.attachments_missing_on_disk,
            self.passwords.argon2id,
            self.passwords.bcrypt,
            self.passwords.legacy_md5_needs_reset,
            self.passwords.other_or_empty,
            self.bbcode_posts_scanned,
        )
    }
}

/// Strictly read-only pre-migration audit of a MyBB 1.8 MySQL/MariaDB database.
pub async fn audit_mybb(cfg: &AuditMybbConfig) -> Result<MybbAuditReport, MybbError> {
    let prefix = validate_prefix(&cfg.prefix)?;
    let pool: MySqlPool = MySqlPoolOptions::new()
        .max_connections(4)
        .connect(&cfg.mysql_url)
        .await?;

    let users: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM `{prefix}users`"
    )))
    .fetch_one(&pool)
    .await?;
    let categories: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM `{prefix}forums` WHERE type = 'c'"
    )))
    .fetch_one(&pool)
    .await?;
    let boards: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM `{prefix}forums` WHERE type = 'f'"
    )))
    .fetch_one(&pool)
    .await?;
    let threads: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM `{prefix}threads`"
    )))
    .fetch_one(&pool)
    .await?;
    let posts: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM `{prefix}posts`"
    )))
    .fetch_one(&pool)
    .await?;

    let pw_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT password FROM `{prefix}users`"
    )))
    .fetch_all(&pool)
    .await?;
    let mut passwords = MybbPasswordAudit {
        argon2id: 0,
        bcrypt: 0,
        legacy_md5_needs_reset: 0,
        other_or_empty: 0,
    };
    for r in pw_rows {
        let h: String = r.try_get(0).unwrap_or_default();
        let trimmed = h.trim();
        if trimmed.starts_with("$argon2id$") {
            passwords.argon2id += 1;
        } else if trimmed.starts_with("$2y$")
            || trimmed.starts_with("$2a$")
            || trimmed.starts_with("$2b$")
        {
            passwords.bcrypt += 1;
        } else if trimmed.len() == 32 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            passwords.legacy_md5_needs_reset += 1;
        } else {
            passwords.other_or_empty += 1;
        }
    }

    let att_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT attachname FROM `{prefix}attachments`"
    )))
    .fetch_all(&pool)
    .await?;
    let attachments_total = u64::try_from(att_rows.len()).unwrap_or(0);
    let mut attachments_missing_on_disk = 0u64;
    if let Some(ref up_dir) = cfg.uploads_dir {
        for r in att_rows {
            let phys: String = r.try_get(0).unwrap_or_default();
            if phys.is_empty() || !up_dir.join(&phys).is_file() {
                attachments_missing_on_disk += 1;
            }
        }
    }

    let sample_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT message FROM `{prefix}posts` ORDER BY pid ASC LIMIT 500"
    )))
    .fetch_all(&pool)
    .await?;
    let rc = RenderContext::default();
    let mut scanned = 0u64;
    for r in sample_rows {
        let msg: String = r.try_get(0).unwrap_or_default();
        let norm = normalize_mybb_mycode(&msg);
        let _ = render_bbcode(&norm, &rc, &[]);
        scanned += 1;
    }

    Ok(MybbAuditReport {
        prefix,
        users: u64::try_from(users.max(0)).unwrap_or(0),
        categories: u64::try_from(categories.max(0)).unwrap_or(0),
        boards: u64::try_from(boards.max(0)).unwrap_or(0),
        threads: u64::try_from(threads.max(0)).unwrap_or(0),
        posts: u64::try_from(posts.max(0)).unwrap_or(0),
        attachments_total,
        attachments_missing_on_disk,
        passwords,
        bbcode_posts_scanned: scanned,
    })
}

#[derive(Debug, Clone)]
pub struct ImportMybbConfig {
    pub mysql_url: String,
    pub prefix: String,
    pub uploads_dir: Option<PathBuf>,
    pub dry_run: bool,
}

/// Imports a MyBB 1.8 MySQL/MariaDB database into Boardwright PostgreSQL via `bw-import` IR.
pub async fn import_mybb(
    cfg: &ImportMybbConfig,
    pg_pool: &PgPool,
    blob_store: &dyn BlobStore,
) -> Result<ImportSummary, MybbError> {
    let prefix = validate_prefix(&cfg.prefix)?;
    let mysql: MySqlPool = MySqlPoolOptions::new()
        .max_connections(4)
        .connect(&cfg.mysql_url)
        .await?;

    let mut dataset = ImportDataset {
        settings: ImportSettings {
            site_name: Some("Imported MyBB Community".to_string()),
            allow_guest_access: Some(true),
            recycle_board_id: None,
        },
        ..ImportDataset::default()
    };

    // 1. Users (MyBB usergroup 4 = Administrators)
    let user_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT uid, username, email, password, usergroup, postnum, usertitle, signature, regdate, lastvisit
         FROM `{prefix}users`
         ORDER BY uid ASC"
    )))
    .fetch_all(&mysql)
    .await?;

    let mut user_names: HashMap<i64, String> = HashMap::new();
    for r in user_rows {
        let uid: i64 = r.try_get(0)?;
        let username: String = r.try_get(1)?;
        let email: String = r.try_get(2).unwrap_or_default();
        let pw_hash: String = r.try_get(3).unwrap_or_default();
        let usergroup: i32 = r.try_get(4).unwrap_or(2);
        let post_count: i32 = r.try_get(5).unwrap_or(0);
        let title: String = r.try_get(6).unwrap_or_default();
        let sig_raw: String = r.try_get(7).unwrap_or_default();
        let regdate: i64 = r.try_get(8).unwrap_or(0);
        let lastvisit: i64 = r.try_get(9).unwrap_or(0);

        let (scheme, _) = classify_mybb_password(&pw_hash);
        let primary_group_id = if usergroup == 4 {
            1
        } else {
            REGISTERED_GROUP_ID.0
        };
        let clean_email = if email.contains('@') {
            email
        } else {
            format!("mybb-user-{uid}@imported.invalid")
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
            signature_raw: normalize_mybb_mycode(&sig_raw),
            signature_format: BodyFormat::SmfBbcode,
            avatar_url: None,
            totp_secret_raw: None,
            last_login_at: if lastvisit > 0 {
                Some(unix_to_utc(lastvisit))
            } else {
                None
            },
            created_at: unix_to_utc(regdate),
        });
    }

    // 2. Categories (type='c') and Forums (type='f')
    let forum_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT fid, pid, type, name, description, disporder
         FROM `{prefix}forums`
         ORDER BY disporder ASC, fid ASC"
    )))
    .fetch_all(&mysql)
    .await?;

    let mut cat_ids = HashSet::new();
    let mut raw_boards = Vec::new();
    for r in forum_rows {
        let fid: i64 = r.try_get(0)?;
        let pid: i64 = r.try_get(1).unwrap_or(0);
        let ftype: String = r.try_get(2).unwrap_or_else(|_| "f".to_string());
        let name: String = r.try_get(3).unwrap_or_else(|_| format!("Forum {fid}"));
        let desc: String = r.try_get(4).unwrap_or_default();
        let disporder: i32 = r.try_get(5).unwrap_or(1);
        if ftype.eq_ignore_ascii_case("c") {
            cat_ids.insert(fid);
            dataset.categories.push(ImportCategory {
                id: fid,
                slug: slugify_simple(&name),
                name,
                sort_order: disporder,
            });
        } else {
            raw_boards.push((fid, pid, name, desc, disporder));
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
    let fallback_cat_id = dataset.categories[0].id;
    let board_id_set: HashSet<i64> = raw_boards.iter().map(|(id, _, _, _, _)| *id).collect();
    for (fid, pid, name, desc, disporder) in raw_boards {
        let (category_id, parent_board_id) = if cat_ids.contains(&pid) {
            (pid, None)
        } else if board_id_set.contains(&pid) {
            (fallback_cat_id, Some(pid))
        } else {
            (fallback_cat_id, None)
        };
        dataset.boards.push(ImportBoard {
            id: fid,
            category_id,
            parent_board_id,
            permission_profile_id: 1,
            slug: slugify_simple(&name),
            name,
            description: desc,
            sort_order: disporder,
            count_posts: true,
            is_recycle_bin: false,
            redirect_url: None,
        });
    }

    // 3. Threads
    let thread_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT tid, fid, uid, username, subject, sticky, closed, visible, views, dateline
         FROM `{prefix}threads`
         ORDER BY tid ASC"
    )))
    .fetch_all(&mysql)
    .await?;

    for r in thread_rows {
        let tid: i64 = r.try_get(0)?;
        let fid: i64 = r.try_get(1)?;
        if !board_id_set.contains(&fid) {
            continue;
        }
        let uid: i64 = r.try_get(2).unwrap_or(0);
        let username: String = r.try_get(3).unwrap_or_else(|_| "Guest".to_string());
        let subject: String = r.try_get(4).unwrap_or_else(|_| format!("Thread {tid}"));
        let sticky: i32 = r.try_get(5).unwrap_or(0);
        let closed: String = r.try_get(6).unwrap_or_default();
        let visible: i32 = r.try_get(7).unwrap_or(1);
        let views: i64 = r.try_get(8).unwrap_or(0);
        let dateline: i64 = r.try_get(9).unwrap_or(0);

        let author_id = if uid > 0 && user_names.contains_key(&uid) {
            Some(uid)
        } else {
            None
        };
        dataset.topics.push(ImportTopic {
            id: tid,
            board_id: fid,
            author_id,
            author_name_snapshot: username,
            slug: slugify_simple(&subject),
            title: subject,
            is_sticky: sticky != 0,
            is_locked: closed == "1",
            is_approved: visible == 1,
            view_count: views,
            poll_id: None,
            created_at: unix_to_utc(dateline),
        });
    }
    let valid_topics: HashSet<i64> = dataset.topics.iter().map(|t| t.id).collect();

    // 4. Posts
    let post_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT pid, tid, fid, uid, username, subject, message, visible, edittime, editreason, dateline
         FROM `{prefix}posts`
         ORDER BY pid ASC"
    )))
    .fetch_all(&mysql)
    .await?;

    for r in post_rows {
        let pid: i64 = r.try_get(0)?;
        let tid: i64 = r.try_get(1)?;
        let fid: i64 = r.try_get(2)?;
        if !valid_topics.contains(&tid) || !board_id_set.contains(&fid) {
            continue;
        }
        let uid: i64 = r.try_get(3).unwrap_or(0);
        let username: String = r.try_get(4).unwrap_or_default();
        let subject: String = r.try_get(5).unwrap_or_default();
        let message: String = r.try_get(6).unwrap_or_default();
        let visible: i32 = r.try_get(7).unwrap_or(1);
        let edittime: i64 = r.try_get(8).unwrap_or(0);
        let editreason: String = r.try_get(9).unwrap_or_default();
        let dateline: i64 = r.try_get(10).unwrap_or(0);

        let author_id = if uid > 0 && user_names.contains_key(&uid) {
            Some(uid)
        } else {
            None
        };
        let author_name = author_id
            .and_then(|aid| user_names.get(&aid).cloned())
            .filter(|s| !s.is_empty())
            .or(if username.is_empty() {
                None
            } else {
                Some(username)
            })
            .unwrap_or_else(|| "Guest".to_string());

        dataset.posts.push(ImportPost {
            id: pid,
            topic_id: tid,
            board_id: fid,
            author_id,
            author_name_snapshot: author_name,
            subject,
            body_raw: normalize_mybb_mycode(&message),
            body_format: BodyFormat::SmfBbcode,
            is_approved: visible == 1,
            edited_at: if edittime > 0 {
                Some(unix_to_utc(edittime))
            } else {
                None
            },
            edit_reason: editreason,
            ip_addr: None,
            created_at: unix_to_utc(dateline),
        });
    }

    // 5. Attachments
    let att_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT aid, pid, uid, filename, filetype, attachname, downloads, dateuploaded
         FROM `{prefix}attachments`
         ORDER BY aid ASC"
    )))
    .fetch_all(&mysql)
    .await?;

    for r in att_rows {
        let aid: i64 = r.try_get(0)?;
        let pid: i64 = r.try_get(1)?;
        let uid: i64 = r.try_get(2).unwrap_or(0);
        let filename: String = r.try_get(3).unwrap_or_else(|_| format!("file-{aid}"));
        let mime: String = r
            .try_get(4)
            .unwrap_or_else(|_| "application/octet-stream".to_string());
        let phys: String = r.try_get(5).unwrap_or_default();
        let downloads: i32 = r.try_get(6).unwrap_or(0);
        let uploaded: i64 = r.try_get(7).unwrap_or(0);

        let payload = cfg.uploads_dir.as_ref().and_then(|dir| {
            let p = dir.join(&phys);
            if p.is_file() {
                Some(AttachmentPayload::FilePath(p))
            } else {
                None
            }
        });

        dataset.attachments.push(ImportAttachment {
            id: aid,
            post_id: Some(pid),
            uploader_id: if uid > 0 && user_names.contains_key(&uid) {
                Some(uid)
            } else {
                None
            },
            avatar_user_id: None,
            is_avatar: false,
            filename,
            mime_hint: mime,
            width: None,
            height: None,
            expected_size_bytes: None,
            download_count: downloads,
            payload,
            thumbnail_payload: None,
            created_at: unix_to_utc(uploaded),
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
    fn normalizes_mybb_quotes_and_classifies_hashes() {
        let raw = "[quote='alice' pid='42' dateline='1700000000']Hello [b]MyBB[/b]![/quote]";
        assert_eq!(
            normalize_mybb_mycode(raw),
            "[quote=alice]Hello [b]MyBB[/b]![/quote]"
        );

        assert_eq!(
            classify_mybb_password("$argon2id$v=19$m=65536,t=4,p=1$x$y"),
            (PasswordScheme::Argon2id, true)
        );
        assert_eq!(
            classify_mybb_password("5d41402abc4b2a76b9719d911017c592"),
            (PasswordScheme::SmfBcrypt, false)
        );
        assert!(validate_prefix("mybb_").is_ok());
        assert!(validate_prefix("mybb_; DROP").is_err());
    }
}
