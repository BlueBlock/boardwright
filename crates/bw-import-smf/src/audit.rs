//! Read-only Wave 0 `boardwright audit smf` engine emitting non-PII JSON (`schema_version = 1`)
//! and Markdown audit reports.

use std::collections::BTreeMap;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::time::Instant;

use bw_bbcode::{CorpusDiagnostics, ParseLimits, parse_with_diagnostics};
use chrono::{DateTime, Utc};
use rayon::prelude::*;
use serde::Serialize;
use sqlx::Row;

use crate::SmfError;
use crate::schema::{SmfGeneration, SmfSchemaInfo, connect_read_only_mysql, introspect_schema};
use crate::tables::{TableBucket, classify_table};
use crate::util::{
    ClassifiedPassword, classify_password_hash, parse_attachment_upload_dirs,
    resolve_attachment_path, resolve_custom_avatar_path,
};

#[derive(Debug, Clone)]
pub struct AuditSmfConfig {
    pub mysql_url: String,
    pub prefix: String,
    pub attachments_dir_overrides: Vec<(Option<i32>, PathBuf)>,
    pub custom_avatar_dir_override: Option<PathBuf>,
    pub bbcode_workers: Option<usize>,
    pub fail_on_missing_attach: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TableCountEntry {
    pub name: String,
    pub rows: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditSourceMeta {
    pub smf_version: String,
    pub detected_generation: SmfGeneration,
    pub table_prefix: String,
    pub database_charset: String,
    pub allow_guest_access: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AuditTableGroups {
    pub wave1_core: Vec<TableCountEntry>,
    pub wave2_interactive: Vec<TableCountEntry>,
    pub optional_plugin: Vec<TableCountEntry>,
    pub skipped_ephemeral: Vec<TableCountEntry>,
    pub unmapped_third_party: Vec<TableCountEntry>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AuditEntityCounts {
    pub members: i64,
    pub categories: i64,
    pub boards: i64,
    pub topics: i64,
    pub posts: i64,
    pub polls: i64,
    pub personal_messages: i64,
    pub attachments: i64,
    pub ban_groups: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditHealth {
    pub counts: AuditEntityCounts,
    pub oldest_post_utc: Option<String>,
    pub newest_post_utc: Option<String>,
    pub orphan_posts: i64,
    pub orphan_topics: i64,
    pub guest_or_missing_author_posts: i64,
    pub duplicate_username_ci: i64,
    pub duplicate_email_ci: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AuditPasswords {
    pub smf_bcrypt: i64,
    pub smf_sha1: i64,
    pub empty_or_disabled: i64,
    pub unknown_format: i64,
    pub tfa_enabled_members: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AuditAttachments {
    pub folders_resolved: usize,
    pub total_rows: i64,
    pub normal_attachments: i64,
    pub avatars: i64,
    pub thumbnails: i64,
    pub present_ok: i64,
    pub size_mismatch: i64,
    pub missing_files: i64,
    pub total_disk_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AuditBbcodeCorpus {
    pub posts_scanned: u64,
    pub duration_ms: u64,
    pub posts_per_second: u64,
    pub panics_count: u64,
    pub malformed_nesting_count: u64,
    pub html_br_posts: u64,
    pub html_entity_posts: u64,
    pub http_external_img_count: u64,
    pub attach_tag_count: u64,
    pub recognized_tags: BTreeMap<String, u64>,
    pub unknown_tags: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SmfAuditReport {
    pub schema_version: u32,
    pub generated_at_utc: String,
    pub source: AuditSourceMeta,
    pub tables: AuditTableGroups,
    pub health: AuditHealth,
    pub passwords: AuditPasswords,
    pub attachments: AuditAttachments,
    pub bbcode_corpus: AuditBbcodeCorpus,
    pub blocking_issues: Vec<String>,
    pub warnings: Vec<String>,
}

impl SmfAuditReport {
    #[must_use]
    pub fn to_markdown(&self) -> String {
        use std::fmt::Write as _;
        let mut md = String::new();
        let _ = writeln!(md, "# Boardwright SMF Audit Report");
        let _ = writeln!(md, "- Generated: `{}`", self.generated_at_utc);
        let _ = writeln!(
            md,
            "- SMF Version: `{}` (`{:?}`), prefix `{}`, charset `{}`",
            self.source.smf_version,
            self.source.detected_generation,
            self.source.table_prefix,
            self.source.database_charset
        );
        let _ = writeln!(md, "\n## Scale & Health");
        let c = &self.health.counts;
        let _ = writeln!(
            md,
            "| Metric | Value |\n|---|---:|\n| Members | {} |\n| Categories | {} |\n| Boards | {} |\n| Topics | {} |\n| Posts | {} |\n| Polls | {} |\n| Personal Messages | {} |\n| Attachments | {} |\n| Ban Groups | {} |\n| Orphan Posts | {} |\n| Orphan Topics | {} |\n| Duplicate Username CI | {} |\n| Duplicate Email CI | {} |",
            c.members,
            c.categories,
            c.boards,
            c.topics,
            c.posts,
            c.polls,
            c.personal_messages,
            c.attachments,
            c.ban_groups,
            self.health.orphan_posts,
            self.health.orphan_topics,
            self.health.duplicate_username_ci,
            self.health.duplicate_email_ci
        );

        let _ = writeln!(md, "\n## Password Hashes");
        let _ = writeln!(
            md,
            "- `smf_bcrypt`: {}\n- `smf_sha1`: {}\n- `empty_or_disabled`: {}\n- `unknown_format`: {}\n- `tfa_enabled_members`: {}",
            self.passwords.smf_bcrypt,
            self.passwords.smf_sha1,
            self.passwords.empty_or_disabled,
            self.passwords.unknown_format,
            self.passwords.tfa_enabled_members
        );

        let _ = writeln!(md, "\n## Attachments");
        let _ = writeln!(
            md,
            "- Folders resolved: {}\n- Total rows: {} (normal={}, avatars={}, thumbnails={})\n- Present OK: {}, Size mismatch: {}, Missing: {}, Total disk bytes: {}",
            self.attachments.folders_resolved,
            self.attachments.total_rows,
            self.attachments.normal_attachments,
            self.attachments.avatars,
            self.attachments.thumbnails,
            self.attachments.present_ok,
            self.attachments.size_mismatch,
            self.attachments.missing_files,
            self.attachments.total_disk_bytes
        );

        let _ = writeln!(md, "\n## BBCode Corpus Check");
        let _ = writeln!(
            md,
            "- Posts scanned: {} in {} ms ({} posts/sec), panics: {}",
            self.bbcode_corpus.posts_scanned,
            self.bbcode_corpus.duration_ms,
            self.bbcode_corpus.posts_per_second,
            self.bbcode_corpus.panics_count
        );
        let _ = writeln!(
            md,
            "- Malformed nesting nodes: {}, HTML `<br>` posts: {}, HTML entity posts: {}, HTTP `[img]`: {}, `[attach]`: {}",
            self.bbcode_corpus.malformed_nesting_count,
            self.bbcode_corpus.html_br_posts,
            self.bbcode_corpus.html_entity_posts,
            self.bbcode_corpus.http_external_img_count,
            self.bbcode_corpus.attach_tag_count
        );
        if !self.bbcode_corpus.unknown_tags.is_empty() {
            let _ = writeln!(md, "- Unknown BBCode tags:");
            for (tag, cnt) in &self.bbcode_corpus.unknown_tags {
                let _ = writeln!(md, "  - `[{tag}]`: {cnt}");
            }
        }

        if !self.tables.unmapped_third_party.is_empty() {
            let _ = writeln!(md, "\n## Unmapped Third-Party Mod Tables");
            for t in &self.tables.unmapped_third_party {
                let _ = writeln!(md, "- `{}` ({} rows)", t.name, t.rows);
            }
        }

        if !self.warnings.is_empty() {
            let _ = writeln!(md, "\n## Warnings");
            for w in &self.warnings {
                let _ = writeln!(md, "- {w}");
            }
        }
        if !self.blocking_issues.is_empty() {
            let _ = writeln!(md, "\n## Blocking Issues");
            for b in &self.blocking_issues {
                let _ = writeln!(md, "- **BLOCKING:** {b}");
            }
        }
        md
    }
}

pub async fn audit_smf(cfg: &AuditSmfConfig) -> Result<SmfAuditReport, SmfError> {
    let pool = connect_read_only_mysql(&cfg.mysql_url).await?;
    let schema = introspect_schema(&pool, &cfg.prefix).await?;

    let mut warnings = Vec::new();
    let mut blocking_issues = Vec::new();

    let tables = classify_all_tables(&pool, &schema).await?;
    let health = check_health(&pool, &schema).await?;
    let passwords = check_passwords(&pool, &schema).await?;
    let attachments = check_attachments(&pool, &schema, cfg).await?;
    let bbcode_corpus = check_bbcode_corpus(&pool, &schema, cfg.bbcode_workers).await?;

    if health.orphan_posts > 0 {
        warnings.push(format!("{} orphan posts found", health.orphan_posts));
    }
    if health.orphan_topics > 0 {
        warnings.push(format!("{} orphan topics found", health.orphan_topics));
    }
    if health.duplicate_username_ci > 0 {
        warnings.push(format!(
            "{} duplicate case-insensitive usernames",
            health.duplicate_username_ci
        ));
    }
    if health.duplicate_email_ci > 0 {
        warnings.push(format!(
            "{} duplicate case-insensitive emails",
            health.duplicate_email_ci
        ));
    }
    if attachments.missing_files > 0 {
        let msg = format!(
            "{} missing attachment files on disk",
            attachments.missing_files
        );
        if cfg.fail_on_missing_attach {
            blocking_issues.push(msg);
        } else {
            warnings.push(msg);
        }
    }
    if attachments.size_mismatch > 0 {
        warnings.push(format!(
            "{} attachment file size mismatches",
            attachments.size_mismatch
        ));
    }
    if passwords.unknown_format > 0 {
        warnings.push(format!(
            "{} accounts have unknown/unsupported password hash formats",
            passwords.unknown_format
        ));
    }
    if bbcode_corpus.panics_count > 0 {
        blocking_issues.push(format!(
            "bw-bbcode panicked {} times during corpus scan",
            bbcode_corpus.panics_count
        ));
    }

    let report = SmfAuditReport {
        schema_version: 1,
        generated_at_utc: Utc::now().to_rfc3339(),
        source: AuditSourceMeta {
            smf_version: schema.smf_version,
            detected_generation: schema.generation,
            table_prefix: schema.prefix,
            database_charset: schema.database_charset,
            allow_guest_access: schema.allow_guest_access,
        },
        tables,
        health,
        passwords,
        attachments,
        bbcode_corpus,
        blocking_issues,
        warnings,
    };
    pool.close().await;
    Ok(report)
}

async fn count_opt(
    pool: &sqlx::MySqlPool,
    schema: &SmfSchemaInfo,
    stem: &str,
) -> Result<i64, SmfError> {
    if !schema.has_prefixed_table(stem) {
        return Ok(0);
    }
    let tbl = schema.tbl(stem);
    Ok(
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM `{tbl}`")))
            .fetch_one(pool)
            .await?,
    )
}

async fn classify_all_tables(
    pool: &sqlx::MySqlPool,
    schema: &SmfSchemaInfo,
) -> Result<AuditTableGroups, SmfError> {
    let mut groups = AuditTableGroups::default();
    for tm in &schema.tables {
        // Ignore unrelated tables in a shared MySQL schema that do not use this SMF prefix.
        if !tm.name.starts_with(&schema.prefix) {
            continue;
        }
        let bucket = classify_table(&schema.prefix, &tm.name);
        let exact_count_bucket = bucket == TableBucket::Wave1Core
            || bucket == TableBucket::Wave2Interactive
            || (bucket == TableBucket::UnmappedThirdParty && tm.rows_approx <= 1_000_000);
        let entry = TableCountEntry {
            name: tm.name.clone(),
            rows: if exact_count_bucket {
                let escaped_tbl = tm.name.replace('`', "``");
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT COUNT(*) FROM `{escaped_tbl}`"
                )))
                .fetch_one(pool)
                .await
                .unwrap_or(i64::try_from(tm.rows_approx).unwrap_or(0))
            } else {
                i64::try_from(tm.rows_approx).unwrap_or(0)
            },
        };
        match bucket {
            TableBucket::Wave1Core => groups.wave1_core.push(entry),
            TableBucket::Wave2Interactive => groups.wave2_interactive.push(entry),
            TableBucket::OptionalPlugin => groups.optional_plugin.push(entry),
            TableBucket::SkippedEphemeral => groups.skipped_ephemeral.push(entry),
            TableBucket::UnmappedThirdParty => groups.unmapped_third_party.push(entry),
        }
    }
    Ok(groups)
}

async fn check_health(
    pool: &sqlx::MySqlPool,
    schema: &SmfSchemaInfo,
) -> Result<AuditHealth, SmfError> {
    let counts = AuditEntityCounts {
        members: count_opt(pool, schema, "members").await?,
        categories: count_opt(pool, schema, "categories").await?,
        boards: count_opt(pool, schema, "boards").await?,
        topics: count_opt(pool, schema, "topics").await?,
        posts: count_opt(pool, schema, "messages").await?,
        polls: count_opt(pool, schema, "polls").await?,
        personal_messages: count_opt(pool, schema, "personal_messages").await?,
        attachments: count_opt(pool, schema, "attachments").await?,
        ban_groups: count_opt(pool, schema, "ban_groups").await?,
    };

    let msg_tbl = schema.tbl("messages");
    let topic_tbl = schema.tbl("topics");
    let board_tbl = schema.tbl("boards");
    let mem_tbl = schema.tbl("members");

    let (min_t, max_t): (Option<i64>, Option<i64>) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT CAST(MIN(poster_time) AS SIGNED), CAST(MAX(poster_time) AS SIGNED) FROM `{msg_tbl}`"
    )))
    .fetch_one(pool)
    .await?;

    let orphan_posts: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM `{msg_tbl}` m
         LEFT JOIN `{topic_tbl}` t ON t.id_topic = m.id_topic
         LEFT JOIN `{board_tbl}` b ON b.id_board = m.id_board
         WHERE t.id_topic IS NULL OR b.id_board IS NULL"
    )))
    .fetch_one(pool)
    .await?;

    let orphan_topics: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM `{topic_tbl}` t
         LEFT JOIN `{msg_tbl}` m1 ON m1.id_msg = t.id_first_msg
         LEFT JOIN `{msg_tbl}` m2 ON m2.id_msg = t.id_last_msg
         WHERE t.id_redirect_topic = 0 AND (m1.id_msg IS NULL OR m2.id_msg IS NULL)"
    )))
    .fetch_one(pool)
    .await?;

    let guest_or_missing_author_posts: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM `{msg_tbl}` m
         LEFT JOIN `{mem_tbl}` u ON u.id_member = m.id_member
         WHERE m.id_member = 0 OR u.id_member IS NULL"
    )))
    .fetch_one(pool)
    .await?;

    let duplicate_username_ci: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT CAST(COALESCE(SUM(cnt - 1), 0) AS SIGNED)
         FROM (SELECT COUNT(*) AS cnt FROM `{mem_tbl}` GROUP BY LOWER(member_name) HAVING COUNT(*) > 1) dup"
    )))
    .fetch_one(pool)
    .await?;

    let duplicate_email_ci: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT CAST(COALESCE(SUM(cnt - 1), 0) AS SIGNED)
         FROM (SELECT COUNT(*) AS cnt FROM `{mem_tbl}` WHERE TRIM(email_address) <> '' GROUP BY LOWER(email_address) HAVING COUNT(*) > 1) dup"
    )))
    .fetch_one(pool)
    .await?;

    Ok(AuditHealth {
        counts,
        oldest_post_utc: min_t
            .and_then(|s| DateTime::<Utc>::from_timestamp(s, 0))
            .map(|d| d.to_rfc3339()),
        newest_post_utc: max_t
            .and_then(|s| DateTime::<Utc>::from_timestamp(s, 0))
            .map(|d| d.to_rfc3339()),
        orphan_posts,
        orphan_topics,
        guest_or_missing_author_posts,
        duplicate_username_ci,
        duplicate_email_ci,
    })
}

async fn check_passwords(
    pool: &sqlx::MySqlPool,
    schema: &SmfSchemaInfo,
) -> Result<AuditPasswords, SmfError> {
    let mem_tbl = schema.tbl("members");
    let mut stats = AuditPasswords::default();
    let mut last_id = 0i64;
    let query_sql = if schema.has_tfa_secret {
        format!(
            "SELECT CAST(id_member AS SIGNED) AS id_member, passwd, COALESCE(tfa_secret, '') AS tfa_secret
             FROM `{mem_tbl}` WHERE id_member > ? ORDER BY id_member ASC LIMIT 5000"
        )
    } else {
        format!(
            "SELECT CAST(id_member AS SIGNED) AS id_member, passwd, '' AS tfa_secret
             FROM `{mem_tbl}` WHERE id_member > ? ORDER BY id_member ASC LIMIT 5000"
        )
    };

    loop {
        let rows = sqlx::query(sqlx::AssertSqlSafe(query_sql.as_str()))
            .bind(last_id)
            .fetch_all(pool)
            .await?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            last_id = row.try_get("id_member")?;
            let passwd: String = row.try_get("passwd")?;
            let tfa: String = row.try_get("tfa_secret")?;
            match classify_password_hash(&passwd) {
                ClassifiedPassword::Bcrypt => stats.smf_bcrypt += 1,
                ClassifiedPassword::Sha1 => stats.smf_sha1 += 1,
                ClassifiedPassword::EmptyOrDisabled => stats.empty_or_disabled += 1,
                ClassifiedPassword::Unknown => stats.unknown_format += 1,
            }
            if !tfa.trim().is_empty() {
                stats.tfa_enabled_members += 1;
            }
        }
    }
    Ok(stats)
}

async fn check_attachments(
    pool: &sqlx::MySqlPool,
    schema: &SmfSchemaInfo,
    cfg: &AuditSmfConfig,
) -> Result<AuditAttachments, SmfError> {
    let dirs = parse_attachment_upload_dirs(
        schema.attachment_upload_dir_raw.as_deref(),
        &cfg.attachments_dir_overrides,
    );
    let custom_avatar_dir = cfg
        .custom_avatar_dir_override
        .clone()
        .or_else(|| schema.custom_avatar_dir_raw.as_deref().map(PathBuf::from));
    let mut stats = AuditAttachments {
        folders_resolved: dirs.len(),
        ..Default::default()
    };
    if !schema.has_prefixed_table("attachments") {
        return Ok(stats);
    }
    let att_tbl = schema.tbl("attachments");
    let sql = format!(
        "SELECT CAST(id_attach AS SIGNED) AS id_attach, CAST(id_folder AS SIGNED) AS id_folder,
                CAST(attachment_type AS SIGNED) AS attachment_type, filename, file_hash, CAST(size AS SIGNED) AS size
         FROM `{att_tbl}` WHERE id_attach > ? ORDER BY id_attach ASC LIMIT 5000"
    );
    let mut last_id = 0i64;
    loop {
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(last_id)
            .fetch_all(pool)
            .await?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            last_id = row.try_get("id_attach")?;
            let id_folder: i32 = row.try_get::<i64, _>("id_folder")? as i32;
            let att_type: i64 = row.try_get("attachment_type")?;
            let filename: String = row.try_get("filename")?;
            let file_hash: String = row.try_get("file_hash")?;
            let expected_size: i64 = row.try_get("size")?;

            stats.total_rows += 1;
            match att_type {
                0 => stats.normal_attachments += 1,
                1 => stats.avatars += 1,
                3 => stats.thumbnails += 1,
                _ => {}
            }

            let resolved = if att_type == 1 {
                resolve_custom_avatar_path(
                    custom_avatar_dir.as_deref(),
                    &dirs,
                    id_folder,
                    last_id,
                    &file_hash,
                    &filename,
                )
            } else {
                resolve_attachment_path(&dirs, id_folder, last_id, &file_hash, &filename)
            };
            if let Some(path) = resolved
                && let Ok(meta) = std::fs::metadata(&path)
            {
                let len = meta.len();
                stats.total_disk_bytes += len;
                if i64::try_from(len).unwrap_or(-1) != expected_size && expected_size > 0 {
                    stats.size_mismatch += 1;
                } else {
                    stats.present_ok += 1;
                }
            } else {
                stats.missing_files += 1;
            }
        }
    }
    Ok(stats)
}

async fn check_bbcode_corpus(
    pool: &sqlx::MySqlPool,
    schema: &SmfSchemaInfo,
    workers: Option<usize>,
) -> Result<AuditBbcodeCorpus, SmfError> {
    let msg_tbl = schema.tbl("messages");
    let sql = format!(
        "SELECT CAST(id_msg AS SIGNED) AS id_msg, body
         FROM `{msg_tbl}` WHERE id_msg > ? ORDER BY id_msg ASC LIMIT 5000"
    );

    let tp = if let Some(n) = workers.filter(|&n| n > 0) {
        Some(
            rayon::ThreadPoolBuilder::new()
                .num_threads(n)
                .build()
                .map_err(|e| SmfError::InvalidArgs(format!("thread pool error: {e}")))?,
        )
    } else {
        None
    };

    let started = Instant::now();
    let mut corpus = AuditBbcodeCorpus::default();
    let mut last_id = 0i64;

    loop {
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(last_id)
            .fetch_all(pool)
            .await?;
        if rows.is_empty() {
            break;
        }
        let mut bodies = Vec::with_capacity(rows.len());
        for row in rows {
            last_id = row.try_get("id_msg")?;
            let body: String = row.try_get("body")?;
            bodies.push(body);
        }
        corpus.posts_scanned += u64::try_from(bodies.len()).unwrap_or(0);

        let scan_fn = || -> Vec<Result<CorpusDiagnostics, ()>> {
            bodies
                .par_iter()
                .map(|b| {
                    std::panic::catch_unwind(AssertUnwindSafe(|| {
                        parse_with_diagnostics(b, ParseLimits::default())
                    }))
                    .map_err(|_| ())
                })
                .collect()
        };

        let chunk_results = match &tp {
            Some(p) => p.install(scan_fn),
            None => scan_fn(),
        };

        for res in chunk_results {
            match res {
                Ok(d) => {
                    corpus.malformed_nesting_count += d.malformed_nesting_count;
                    if d.html_br_count > 0 {
                        corpus.html_br_posts += 1;
                    }
                    if d.html_entity_count > 0 {
                        corpus.html_entity_posts += 1;
                    }
                    corpus.http_external_img_count += d.http_external_img_count;
                    corpus.attach_tag_count += d.attach_tag_count;
                    for (k, v) in d.recognized_tags {
                        *corpus.recognized_tags.entry(k).or_default() += v;
                    }
                    for (k, v) in d.unknown_tags {
                        *corpus.unknown_tags.entry(k).or_default() += v;
                    }
                }
                Err(()) => corpus.panics_count += 1,
            }
        }
    }

    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
    corpus.duration_ms = elapsed_ms;
    corpus.posts_per_second = (corpus.posts_scanned * 1000)
        .checked_div(elapsed_ms)
        .unwrap_or(corpus.posts_scanned);
    Ok(corpus)
}
