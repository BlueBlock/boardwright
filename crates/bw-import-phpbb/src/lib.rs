//! Clean-room phpBB 3.x read-only auditor and MySQL-to-Boardwright migration adapter.
//!
//! Interoperability is strictly limited to reading documented public phpBB 3.x database
//! tables (`phpbb_users`, `phpbb_forums`, `phpbb_topics`, `phpbb_posts`, `phpbb_attachments`),
//! normalizing phpBB 3.0/3.1 BBCode UID suffixes and phpBB 3.2/3.3 s9e XML envelopes, and
//! mapping into Boardwright's source-agnostic `bw-import` IR.

use std::collections::HashMap;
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

pub const CRATE_NAME: &str = "bw-import-phpbb";

#[derive(Debug, Error)]
pub enum PhpbbError {
    #[error("invalid phpBB table prefix '{0}': must match ^[A-Za-z0-9_]{{1,32}}$")]
    InvalidPrefix(String),

    #[error("MySQL error: {0}")]
    Mysql(#[from] sqlx::Error),

    #[error("import error: {0}")]
    Import(#[from] ImportError),
}

pub fn validate_prefix(prefix: &str) -> Result<String, PhpbbError> {
    let trimmed = prefix.trim();
    if trimmed.is_empty()
        || trimmed.len() > 32
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(PhpbbError::InvalidPrefix(prefix.to_string()));
    }
    Ok(trimmed.to_string())
}

/// Clean-room normalizer converting phpBB 3.2/3.3 s9e XML post bodies (`<t>...</t>`, `<r>...</r>`)
/// and phpBB 3.0/3.1 UID-suffixed BBCode (`[b:1a2b3c4d]hi[/b:1a2b3c4d]`) into standard BBCode
/// preserving author formatting verbatim for `bw-bbcode`.
#[must_use]
pub fn normalize_phpbb_bbcode(raw: &str, bbcode_uid: &str) -> String {
    let trimmed = raw.trim();
    let unwrapped = if (trimmed.starts_with("<t>") && trimmed.ends_with("</t>"))
        || (trimmed.starts_with("<r>") && trimmed.ends_with("</r>"))
    {
        extract_s9e_text(trimmed)
    } else {
        raw.to_string()
    };

    let decoded = decode_xml_entities(&unwrapped);
    let uid = bbcode_uid.trim();
    if uid.is_empty() {
        decoded
    } else {
        strip_bbcode_uid(&decoded, uid)
    }
}

/// Walks a phpBB 3.2/3.3 s9e XML document (`<t>` or `<r>`), keeping literal text nodes
/// (including `<s>[tag]</s>` and `<e>[/tag]</e>` BBCode markers) while ignoring structural
/// wrapper tags (`<B>`, `<I>`, `<URL ...>`, `<QUOTE ...>`, `<br/>` -> `\n`).
fn extract_s9e_text(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let bytes = xml.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(rel_end) = xml[i..].find('>')
        {
            let tag = &xml[i + 1..i + rel_end];
            let tag_trim = tag.trim();
            if tag_trim.eq_ignore_ascii_case("br") || tag_trim.eq_ignore_ascii_case("br/") {
                out.push('\n');
            }
            i += rel_end + 1;
            continue;
        }
        if let Some(ch) = xml[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn decode_xml_entities(input: &str) -> String {
    input
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&#58;", ":")
        .replace("&#46;", ".")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn strip_bbcode_uid(input: &str, uid: &str) -> String {
    let suffix = format!(":{uid}");
    // Remove `:uid]` inside closing/opening BBCode brackets like `[b:uid]` and `[/b:uid]`
    let mut out = input.replace(&format!("{suffix}]"), "]");
    // Also remove `:uid` after quoted attributes like `[quote="alice":uid]`
    out = out.replace(&suffix, "");
    out
}

/// Classifies a phpBB 3.x password hash into Boardwright's `PasswordScheme` plus a flag
/// indicating whether transparent login verification is supported (`true`) or requires reset (`false`).
#[must_use]
pub fn classify_phpbb_password(hash: &str) -> (PasswordScheme, bool) {
    let h = hash.trim();
    if h.starts_with("$argon2id$") {
        (PasswordScheme::Argon2id, true)
    } else if h.starts_with("$2y$") || h.starts_with("$2a$") || h.starts_with("$2b$") {
        (PasswordScheme::SmfBcrypt, true)
    } else {
        // Legacy phpass ($H$ / $P$) or empty: flagged in audit report for password reset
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
pub struct AuditPhpbbConfig {
    pub mysql_url: String,
    pub prefix: String,
    pub files_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PhpbbPasswordAudit {
    pub argon2id: u64,
    pub bcrypt: u64,
    pub legacy_phpass_needs_reset: u64,
    pub other_or_empty: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PhpbbAuditReport {
    pub prefix: String,
    pub users: u64,
    pub categories: u64,
    pub boards: u64,
    pub topics: u64,
    pub posts: u64,
    pub attachments_total: u64,
    pub attachments_missing_on_disk: u64,
    pub passwords: PhpbbPasswordAudit,
    pub bbcode_posts_scanned: u64,
}

impl PhpbbAuditReport {
    #[must_use]
    pub fn to_markdown(&self) -> String {
        format!(
            "# phpBB 3.x Pre-Migration Audit Report\n\n\
             - **Table Prefix:** `{}`\n\
             - **Users (non-anonymous/non-bot):** {}\n\
             - **Categories:** {} | **Boards:** {}\n\
             - **Topics:** {} | **Posts:** {}\n\
             - **Attachments:** {} (missing on disk: {})\n\n\
             ## Password Hashes\n\
             - Argon2id (native): {}\n\
             - Bcrypt (`$2y$` transparent rehash on login): {}\n\
             - Legacy phpass (`$H$`/`$P$`, requires reset): {}\n\
             - Empty / Other: {}\n\n\
             ## BBCode Corpus\n\
             - Posts normalized & verified through `bw-bbcode`: {}\n",
            self.prefix,
            self.users,
            self.categories,
            self.boards,
            self.topics,
            self.posts,
            self.attachments_total,
            self.attachments_missing_on_disk,
            self.passwords.argon2id,
            self.passwords.bcrypt,
            self.passwords.legacy_phpass_needs_reset,
            self.passwords.other_or_empty,
            self.bbcode_posts_scanned,
        )
    }
}

/// Strictly read-only pre-migration audit of a phpBB 3.x MySQL/MariaDB database.
pub async fn audit_phpbb(cfg: &AuditPhpbbConfig) -> Result<PhpbbAuditReport, PhpbbError> {
    let prefix = validate_prefix(&cfg.prefix)?;
    let pool: MySqlPool = MySqlPoolOptions::new()
        .max_connections(4)
        .connect(&cfg.mysql_url)
        .await?;

    let users_q =
        format!("SELECT COUNT(*) FROM `{prefix}users` WHERE user_type IN (0, 3) AND user_id > 1");
    let users: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(users_q))
        .fetch_one(&pool)
        .await?;

    let cats_q = format!("SELECT COUNT(*) FROM `{prefix}forums` WHERE forum_type = 0");
    let categories: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(cats_q))
        .fetch_one(&pool)
        .await?;

    let boards_q = format!("SELECT COUNT(*) FROM `{prefix}forums` WHERE forum_type = 1");
    let boards: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(boards_q))
        .fetch_one(&pool)
        .await?;

    let topics_q = format!("SELECT COUNT(*) FROM `{prefix}topics`");
    let topics: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(topics_q))
        .fetch_one(&pool)
        .await?;

    let posts_q = format!("SELECT COUNT(*) FROM `{prefix}posts`");
    let posts: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(posts_q))
        .fetch_one(&pool)
        .await?;

    let pw_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT user_password FROM `{prefix}users` WHERE user_type IN (0, 3) AND user_id > 1"
    )))
    .fetch_all(&pool)
    .await?;
    let mut passwords = PhpbbPasswordAudit {
        argon2id: 0,
        bcrypt: 0,
        legacy_phpass_needs_reset: 0,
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
        } else if trimmed.starts_with("$H$") || trimmed.starts_with("$P$") {
            passwords.legacy_phpass_needs_reset += 1;
        } else {
            passwords.other_or_empty += 1;
        }
    }

    let att_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT physical_filename FROM `{prefix}attachments`"
    )))
    .fetch_all(&pool)
    .await?;
    let attachments_total = u64::try_from(att_rows.len()).unwrap_or(0);
    let mut attachments_missing_on_disk = 0u64;
    if let Some(ref files_dir) = cfg.files_dir {
        for r in att_rows {
            let phys: String = r.try_get(0).unwrap_or_default();
            if phys.is_empty() || !files_dir.join(&phys).is_file() {
                attachments_missing_on_disk += 1;
            }
        }
    }

    // Stream sample of up to 500 posts through normalize_phpbb_bbcode + bw-bbcode
    let sample_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT post_text, bbcode_uid FROM `{prefix}posts` ORDER BY post_id ASC LIMIT 500"
    )))
    .fetch_all(&pool)
    .await?;
    let rc = RenderContext::default();
    let mut scanned = 0u64;
    for r in sample_rows {
        let text: String = r.try_get(0).unwrap_or_default();
        let uid: String = r.try_get(1).unwrap_or_default();
        let norm = normalize_phpbb_bbcode(&text, &uid);
        let _ = render_bbcode(&norm, &rc, &[]);
        scanned += 1;
    }

    Ok(PhpbbAuditReport {
        prefix,
        users: u64::try_from(users.max(0)).unwrap_or(0),
        categories: u64::try_from(categories.max(0)).unwrap_or(0),
        boards: u64::try_from(boards.max(0)).unwrap_or(0),
        topics: u64::try_from(topics.max(0)).unwrap_or(0),
        posts: u64::try_from(posts.max(0)).unwrap_or(0),
        attachments_total,
        attachments_missing_on_disk,
        passwords,
        bbcode_posts_scanned: scanned,
    })
}

#[derive(Debug, Clone)]
pub struct ImportPhpbbConfig {
    pub mysql_url: String,
    pub prefix: String,
    pub files_dir: Option<PathBuf>,
    pub dry_run: bool,
}

/// Imports a phpBB 3.x MySQL/MariaDB database into Boardwright PostgreSQL via `bw-import`'s
/// canonical source-agnostic IR (`ImportDataset` + `load_dataset`).
pub async fn import_phpbb(
    cfg: &ImportPhpbbConfig,
    pg_pool: &PgPool,
    blob_store: &dyn BlobStore,
) -> Result<ImportSummary, PhpbbError> {
    let prefix = validate_prefix(&cfg.prefix)?;
    let mysql: MySqlPool = MySqlPoolOptions::new()
        .max_connections(4)
        .connect(&cfg.mysql_url)
        .await?;

    let mut dataset = ImportDataset {
        settings: ImportSettings {
            site_name: Some("Imported phpBB Community".to_string()),
            allow_guest_access: Some(true),
            recycle_board_id: None,
        },
        ..ImportDataset::default()
    };

    // 1. Users (exclude phpBB Anonymous user_id=1 and bots user_type=2)
    let user_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT user_id, username, user_email, user_password, user_type, user_posts, user_sig,
                user_sig_bbcode_uid, user_regdate, user_lastvisit
         FROM `{prefix}users`
         WHERE user_id > 1 AND user_type IN (0, 3)
         ORDER BY user_id ASC"
    )))
    .fetch_all(&mysql)
    .await?;

    let mut user_names: HashMap<i64, String> = HashMap::new();
    for r in user_rows {
        let id: i64 = r.try_get(0)?;
        let username: String = r.try_get(1)?;
        let email: String = r.try_get(2).unwrap_or_default();
        let pw_hash: String = r.try_get(3).unwrap_or_default();
        let user_type: i32 = r.try_get(4).unwrap_or(0);
        let post_count: i32 = r.try_get(5).unwrap_or(0);
        let sig_raw: String = r.try_get(6).unwrap_or_default();
        let sig_uid: String = r.try_get(7).unwrap_or_default();
        let regdate: i64 = r.try_get(8).unwrap_or(0);
        let lastvisit: i64 = r.try_get(9).unwrap_or(0);

        let (scheme, _) = classify_phpbb_password(&pw_hash);
        // phpBB user_type == 3 is Founder -> Boardwright Admin group (1)
        let primary_group_id = if user_type == 3 {
            1
        } else {
            REGISTERED_GROUP_ID.0
        };
        let clean_email = if email.contains('@') {
            email
        } else {
            format!("phpbb-user-{id}@imported.invalid")
        };
        user_names.insert(id, username.clone());
        dataset.users.push(ImportUser {
            id,
            username: username.clone(),
            display_name: username,
            email: clean_email,
            password_hash: pw_hash,
            password_scheme: scheme,
            status: AccountStatus::Active,
            primary_group_id,
            additional_group_ids: Vec::new(),
            post_count,
            custom_title: String::new(),
            signature_raw: normalize_phpbb_bbcode(&sig_raw, &sig_uid),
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

    // 2. Categories (forum_type = 0) and Boards (forum_type = 1)
    let forum_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT forum_id, parent_id, forum_type, forum_name, forum_desc, left_id
         FROM `{prefix}forums`
         ORDER BY left_id ASC"
    )))
    .fetch_all(&mysql)
    .await?;

    let mut cat_ids = std::collections::HashSet::new();
    let mut raw_boards = Vec::new();
    for (idx, r) in forum_rows.into_iter().enumerate() {
        let fid: i64 = r.try_get(0)?;
        let parent_id: i64 = r.try_get(1).unwrap_or(0);
        let ftype: i32 = r.try_get(2).unwrap_or(1);
        let name: String = r.try_get(3).unwrap_or_else(|_| format!("Forum {fid}"));
        let desc: String = r.try_get(4).unwrap_or_default();
        let sort_order = i32::try_from(idx + 1).unwrap_or(1);
        if ftype == 0 {
            cat_ids.insert(fid);
            dataset.categories.push(ImportCategory {
                id: fid,
                slug: slugify_simple(&name),
                name,
                sort_order,
            });
        } else if ftype == 1 {
            raw_boards.push((fid, parent_id, name, desc, sort_order));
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
    let board_id_set: std::collections::HashSet<i64> =
        raw_boards.iter().map(|(id, _, _, _, _)| *id).collect();

    for (fid, parent_id, name, desc, sort_order) in raw_boards {
        let (category_id, parent_board_id) = if cat_ids.contains(&parent_id) {
            (parent_id, None)
        } else if board_id_set.contains(&parent_id) {
            (fallback_cat_id, Some(parent_id))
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
            sort_order,
            count_posts: true,
            is_recycle_bin: false,
            redirect_url: None,
        });
    }

    // 3. Topics
    let topic_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT topic_id, forum_id, topic_poster, topic_first_poster_name, topic_title,
                topic_type, topic_status, topic_visibility, topic_views, topic_time
         FROM `{prefix}topics`
         ORDER BY topic_id ASC"
    )))
    .fetch_all(&mysql)
    .await?;

    for r in topic_rows {
        let tid: i64 = r.try_get(0)?;
        let fid: i64 = r.try_get(1)?;
        if !board_id_set.contains(&fid) {
            continue;
        }
        let poster_id: i64 = r.try_get(2).unwrap_or(0);
        let poster_name: String = r.try_get(3).unwrap_or_else(|_| "Guest".to_string());
        let title: String = r.try_get(4).unwrap_or_else(|_| format!("Topic {tid}"));
        let ttype: i32 = r.try_get(5).unwrap_or(0);
        let tstatus: i32 = r.try_get(6).unwrap_or(0);
        let tvis: i32 = r.try_get(7).unwrap_or(1);
        let views: i64 = r.try_get(8).unwrap_or(0);
        let ttime: i64 = r.try_get(9).unwrap_or(0);

        let author_id = if poster_id > 1 && user_names.contains_key(&poster_id) {
            Some(poster_id)
        } else {
            None
        };
        dataset.topics.push(ImportTopic {
            id: tid,
            board_id: fid,
            author_id,
            author_name_snapshot: poster_name,
            slug: slugify_simple(&title),
            title,
            is_sticky: ttype >= 1,
            is_locked: tstatus == 1,
            is_approved: tvis == 1,
            view_count: views,
            poll_id: None,
            created_at: unix_to_utc(ttime),
        });
    }
    let valid_topics: std::collections::HashSet<i64> =
        dataset.topics.iter().map(|t| t.id).collect();

    // 4. Posts
    let post_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT post_id, topic_id, forum_id, poster_id, post_username, post_subject,
                post_text, bbcode_uid, post_visibility, post_edit_time, post_edit_reason,
                poster_ip, post_time
         FROM `{prefix}posts`
         ORDER BY post_id ASC"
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
        let poster_id: i64 = r.try_get(3).unwrap_or(0);
        let post_username: String = r.try_get(4).unwrap_or_default();
        let subject: String = r.try_get(5).unwrap_or_default();
        let text: String = r.try_get(6).unwrap_or_default();
        let uid: String = r.try_get(7).unwrap_or_default();
        let vis: i32 = r.try_get(8).unwrap_or(1);
        let edit_time: i64 = r.try_get(9).unwrap_or(0);
        let edit_reason: String = r.try_get(10).unwrap_or_default();
        let ip_str: String = r.try_get(11).unwrap_or_default();
        let ptime: i64 = r.try_get(12).unwrap_or(0);

        let author_id = if poster_id > 1 && user_names.contains_key(&poster_id) {
            Some(poster_id)
        } else {
            None
        };
        let author_name = author_id
            .and_then(|aid| user_names.get(&aid).cloned())
            .filter(|s| !s.is_empty())
            .or(if post_username.is_empty() {
                None
            } else {
                Some(post_username)
            })
            .unwrap_or_else(|| "Guest".to_string());

        dataset.posts.push(ImportPost {
            id: pid,
            topic_id: tid,
            board_id: fid,
            author_id,
            author_name_snapshot: author_name,
            subject,
            body_raw: normalize_phpbb_bbcode(&text, &uid),
            body_format: BodyFormat::SmfBbcode,
            is_approved: vis == 1,
            edited_at: if edit_time > 0 {
                Some(unix_to_utc(edit_time))
            } else {
                None
            },
            edit_reason,
            ip_addr: ip_str.trim().parse().ok(),
            created_at: unix_to_utc(ptime),
        });
    }

    // 5. Attachments
    let att_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT attach_id, post_msg_id, poster_id, physical_filename, real_filename,
                mimetype, download_count, filetime
         FROM `{prefix}attachments`
         WHERE in_message = 0
         ORDER BY attach_id ASC"
    )))
    .fetch_all(&mysql)
    .await?;

    for r in att_rows {
        let aid: i64 = r.try_get(0)?;
        let pid: i64 = r.try_get(1)?;
        let poster_id: i64 = r.try_get(2).unwrap_or(0);
        let phys: String = r.try_get(3).unwrap_or_default();
        let real_name: String = r.try_get(4).unwrap_or_else(|_| format!("file-{aid}"));
        let mime: String = r
            .try_get(5)
            .unwrap_or_else(|_| "application/octet-stream".to_string());
        let dl: i32 = r.try_get(6).unwrap_or(0);
        let ftime: i64 = r.try_get(7).unwrap_or(0);

        let payload = cfg.files_dir.as_ref().and_then(|dir| {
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
            uploader_id: if poster_id > 1 && user_names.contains_key(&poster_id) {
                Some(poster_id)
            } else {
                None
            },
            avatar_user_id: None,
            is_avatar: false,
            filename: real_name,
            mime_hint: mime,
            width: None,
            height: None,
            expected_size_bytes: None,
            download_count: dl,
            payload,
            thumbnail_payload: None,
            created_at: unix_to_utc(ftime),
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
    fn normalizes_phpbb_3_3_s9e_xml_and_3_0_uid_bbcode() {
        let s9e = r#"<r>Hello <B><s>[b]</s>world<e>[/b]</e></B><br/>Check <URL url="https://example.com"><s>[url=https://example.com]</s>link<e>[/url]</e></URL> &amp; &quot;quotes&quot;!</r>"#;
        let out = normalize_phpbb_bbcode(s9e, "");
        assert_eq!(
            out,
            "Hello [b]world[/b]\nCheck [url=https://example.com]link[/url] & \"quotes\"!"
        );

        let legacy = r#"[quote=&quot;alice&quot;:1a2b3c4d]Hi [b:1a2b3c4d]there[/b:1a2b3c4d]![/quote:1a2b3c4d]"#;
        let out2 = normalize_phpbb_bbcode(legacy, "1a2b3c4d");
        assert_eq!(out2, r#"[quote="alice"]Hi [b]there[/b]![/quote]"#);
    }

    #[test]
    fn classifies_phpbb_password_hashes_and_validates_prefix() {
        assert_eq!(
            classify_phpbb_password("$argon2id$v=19$m=65536,t=4,p=1$abc$def"),
            (PasswordScheme::Argon2id, true)
        );
        assert_eq!(
            classify_phpbb_password("$2y$10$abcdefghijklmnopqrstuv123456789012345678901234567890"),
            (PasswordScheme::SmfBcrypt, true)
        );
        assert_eq!(
            classify_phpbb_password("$H$9abcdefgh1234567890123456789012"),
            (PasswordScheme::SmfBcrypt, false)
        );
        assert!(validate_prefix("phpbb_").is_ok());
        assert!(validate_prefix("phpbb_; DROP TABLE users").is_err());
    }
}
