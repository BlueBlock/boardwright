//! Read-only MySQL connection helper and SMF 2.0 vs. 2.1 schema introspection.

use std::collections::{HashMap, HashSet};

use sqlx::mysql::{MySqlPoolOptions, MySqlRow};
use sqlx::{MySqlPool, Row};

use crate::SmfError;
use crate::util::validate_prefix;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SmfGeneration {
    Smf20,
    Smf21,
}

#[derive(Debug, Clone)]
pub struct TableMeta {
    pub name: String,
    pub rows_approx: u64,
    pub charset: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SmfSchemaInfo {
    pub prefix: String,
    pub database_name: String,
    pub smf_version: String,
    pub generation: SmfGeneration,
    pub database_charset: String,
    pub allow_guest_access: bool,
    pub site_name: Option<String>,
    pub attachment_upload_dir_raw: Option<String>,
    pub custom_avatar_dir_raw: Option<String>,
    pub recycle_enable: bool,
    pub recycle_board_id: Option<i64>,
    pub tables: Vec<TableMeta>,
    pub table_names: HashSet<String>,
    pub poster_ip_is_binary: bool,
    pub pm_ip_is_binary: bool,
    pub ban_ip_is_binary: bool,
    pub has_board_permissions_view: bool,
    pub has_smiley_files: bool,
    pub has_user_drafts: bool,
    pub has_tfa_secret: bool,
    pub has_tfa_required: bool,
    pub has_user_alerts: bool,
    pub has_approval_queue: bool,
    pub has_group_moderators: bool,
}

impl SmfSchemaInfo {
    #[must_use]
    pub fn has_prefixed_table(&self, stem: &str) -> bool {
        let full = format!("{}{stem}", self.prefix).to_ascii_lowercase();
        self.table_names.contains(&full)
    }

    #[must_use]
    pub fn tbl(&self, stem: &str) -> String {
        format!("{}{stem}", self.prefix)
    }
}

/// Connects to MySQL/MariaDB forcing `SET SESSION TRANSACTION READ ONLY` on every connection.
pub async fn connect_read_only_mysql(mysql_url: &str) -> Result<MySqlPool, SmfError> {
    let pool = MySqlPoolOptions::new()
        .max_connections(4)
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::query("SET SESSION TRANSACTION READ ONLY")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(mysql_url)
        .await?;
    Ok(pool)
}

pub async fn introspect_schema(pool: &MySqlPool, prefix: &str) -> Result<SmfSchemaInfo, SmfError> {
    validate_prefix(prefix)?;

    let database_name: String = sqlx::query_scalar("SELECT DATABASE()")
        .fetch_optional(pool)
        .await?
        .flatten()
        .ok_or_else(|| {
            SmfError::Blocked("MySQL connection does not select a target database".to_string())
        })?;

    let db_charset: String = sqlx::query_scalar(
        "SELECT DEFAULT_CHARACTER_SET_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = ?",
    )
    .bind(&database_name)
    .fetch_optional(pool)
    .await?
    .unwrap_or_else(|| "utf8mb4".to_string());

    let table_rows: Vec<(String, Option<u64>, Option<String>)> = sqlx::query_as(
        "SELECT t.TABLE_NAME, t.TABLE_ROWS, c.CHARACTER_SET_NAME
         FROM information_schema.TABLES t
         LEFT JOIN information_schema.COLLATION_CHARACTER_SET_APPLICABILITY c
           ON c.COLLATION_NAME = t.TABLE_COLLATION
         WHERE t.TABLE_SCHEMA = ? AND t.TABLE_TYPE = 'BASE TABLE'
         ORDER BY t.TABLE_NAME ASC",
    )
    .bind(&database_name)
    .fetch_all(pool)
    .await?;

    let mut tables = Vec::with_capacity(table_rows.len());
    let mut table_names = HashSet::with_capacity(table_rows.len());
    for (name, rows, charset) in table_rows {
        table_names.insert(name.to_ascii_lowercase());
        tables.push(TableMeta {
            name,
            rows_approx: rows.unwrap_or(0),
            charset,
        });
    }

    // Verify core required stock tables exist.
    for required in [
        "categories",
        "boards",
        "topics",
        "messages",
        "members",
        "settings",
    ] {
        let full = format!("{prefix}{required}").to_ascii_lowercase();
        if !table_names.contains(&full) {
            return Err(SmfError::Blocked(format!(
                "missing required stock SMF table '{prefix}{required}'"
            )));
        }
    }

    let settings_tbl = format!("{prefix}settings");
    let settings_rows: Vec<MySqlRow> = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT variable, value FROM `{settings_tbl}`"
    )))
    .fetch_all(pool)
    .await?;
    let mut settings_map: HashMap<String, String> = HashMap::with_capacity(settings_rows.len());
    for row in settings_rows {
        let k: String = row.try_get("variable")?;
        let v: Option<String> = row.try_get("value")?;
        settings_map.insert(k, v.unwrap_or_default());
    }

    let smf_version = settings_map
        .get("smfVersion")
        .cloned()
        .unwrap_or_else(|| "unknown".to_string());

    let has_board_permissions_view =
        table_names.contains(&format!("{prefix}board_permissions_view").to_ascii_lowercase());
    let has_smiley_files =
        table_names.contains(&format!("{prefix}smiley_files").to_ascii_lowercase());
    let has_user_drafts =
        table_names.contains(&format!("{prefix}user_drafts").to_ascii_lowercase());
    let has_user_alerts =
        table_names.contains(&format!("{prefix}user_alerts").to_ascii_lowercase());
    let has_approval_queue =
        table_names.contains(&format!("{prefix}approval_queue").to_ascii_lowercase());
    let has_group_moderators =
        table_names.contains(&format!("{prefix}group_moderators").to_ascii_lowercase());

    let generation =
        if smf_version.contains("2.1") || has_board_permissions_view || has_smiley_files {
            SmfGeneration::Smf21
        } else {
            SmfGeneration::Smf20
        };

    let poster_ip_is_binary = column_is_binary(
        pool,
        &database_name,
        &format!("{prefix}messages"),
        "poster_ip",
    )
    .await?;
    let pm_ip_is_binary = column_is_binary(
        pool,
        &database_name,
        &format!("{prefix}personal_messages"),
        "from_ip",
    )
    .await
    .unwrap_or(false);
    let ban_ip_is_binary = column_exists(
        pool,
        &database_name,
        &format!("{prefix}ban_items"),
        "ip_low",
    )
    .await?;
    let has_tfa_secret = column_exists(
        pool,
        &database_name,
        &format!("{prefix}members"),
        "tfa_secret",
    )
    .await?;
    let has_tfa_required = column_exists(
        pool,
        &database_name,
        &format!("{prefix}membergroups"),
        "tfa_required",
    )
    .await?;

    let allow_guest_access = settings_map
        .get("allow_guestAccess")
        .is_some_and(|v| v.trim() == "1");
    let site_name = settings_map
        .get("mbname")
        .map(|s| crate::util::decode_smf_entities(s));
    let attachment_upload_dir_raw = settings_map.get("attachmentUploadDir").cloned();
    let custom_avatar_dir_raw = settings_map
        .get("custom_avatar_dir")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let recycle_enable = settings_map
        .get("recycle_enable")
        .is_some_and(|v| v.trim() == "1");
    let recycle_board_id = settings_map
        .get("recycle_board")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|&id| id > 0);

    Ok(SmfSchemaInfo {
        prefix: prefix.to_string(),
        database_name,
        smf_version,
        generation,
        database_charset: db_charset,
        allow_guest_access,
        site_name,
        attachment_upload_dir_raw,
        custom_avatar_dir_raw,
        recycle_enable,
        recycle_board_id,
        tables,
        table_names,
        poster_ip_is_binary,
        pm_ip_is_binary,
        ban_ip_is_binary,
        has_board_permissions_view,
        has_smiley_files,
        has_user_drafts,
        has_tfa_secret,
        has_tfa_required,
        has_user_alerts,
        has_approval_queue,
        has_group_moderators,
    })
}

async fn column_is_binary(
    pool: &MySqlPool,
    db: &str,
    table: &str,
    column: &str,
) -> Result<bool, SmfError> {
    let dt: Option<String> = sqlx::query_scalar(
        "SELECT LOWER(DATA_TYPE)
         FROM information_schema.COLUMNS
         WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND COLUMN_NAME = ?",
    )
    .bind(db)
    .bind(table)
    .bind(column)
    .fetch_optional(pool)
    .await?;
    Ok(matches!(
        dt.as_deref(),
        Some("varbinary" | "binary" | "blob")
    ))
}

async fn column_exists(
    pool: &MySqlPool,
    db: &str,
    table: &str,
    column: &str,
) -> Result<bool, SmfError> {
    let cnt: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM information_schema.COLUMNS
         WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND COLUMN_NAME = ?",
    )
    .bind(db)
    .bind(table)
    .bind(column)
    .fetch_one(pool)
    .await?;
    Ok(cnt > 0)
}
