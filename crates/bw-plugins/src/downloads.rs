//! First-party `bw-downloads` plugin (`PLG-004`):
//! Opt-in Downloads & Resource Directory with categories, version history, changelogs,
//! EXIF-stripped screenshots, download counters, RBAC-scoped `BlobStore` / S3 downloads,
//! and automatically linked forum discussion topics.

use async_trait::async_trait;
use bw_bbcode::{RenderContext, render_markdown};
use bw_core::plugin::{BoardwrightPlugin, PluginMetadata, PluginMigration, PluginPermissionDef};
use bw_core::rbac::{PermissionEffect, PermissionScope};
use bw_core::types::{BoardId, TopicId, UserId};
use bw_db::error::DbError;
use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct DownloadCategoryRecord {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub linked_board_id: Option<i64>,
    pub sort_order: i32,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct DownloadResourceSummary {
    pub id: i64,
    pub category_id: i64,
    pub category_name: String,
    pub category_slug: String,
    pub linked_board_id: Option<i64>,
    pub author_id: i64,
    pub author_name: String,
    pub title: String,
    pub slug: String,
    pub tagline: String,
    pub latest_version: String,
    pub download_count: i64,
    pub discussion_topic_id: Option<i64>,
    pub updated_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct DownloadResourceDetail {
    pub id: i64,
    pub category_id: i64,
    pub category_name: String,
    pub linked_board_id: Option<i64>,
    pub author_id: i64,
    pub author_name: String,
    pub title: String,
    pub slug: String,
    pub tagline: String,
    pub description_raw: String,
    pub description_html: String,
    pub latest_version: String,
    pub download_count: i64,
    pub discussion_topic_id: Option<i64>,
    pub is_deleted: bool,
    pub updated_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct DownloadVersionRecord {
    pub id: i64,
    pub resource_id: i64,
    pub version_label: String,
    pub changelog_raw: String,
    pub changelog_html: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub sha256: Vec<u8>,
    pub storage_key: String,
    pub download_count: i64,
    pub uploader_id: Option<i64>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct DownloadScreenshotRecord {
    pub id: i64,
    pub resource_id: i64,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub storage_key: String,
    pub caption: String,
    pub sort_order: i32,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewDownloadResourceInput<'a> {
    pub category_id: i64,
    pub author_id: UserId,
    pub title: &'a str,
    pub slug: &'a str,
    pub tagline: &'a str,
    pub description_raw: &'a str,
    pub discussion_topic_id: Option<TopicId>,
    pub version_label: &'a str,
    pub changelog_raw: &'a str,
    pub filename: &'a str,
    pub mime_type: &'a str,
    pub size_bytes: i64,
    pub sha256: &'a [u8],
    pub storage_key: &'a str,
}

#[derive(Debug, Clone)]
pub struct NewDownloadVersionInput<'a> {
    pub resource_id: i64,
    pub uploader_id: UserId,
    pub version_label: &'a str,
    pub changelog_raw: &'a str,
    pub filename: &'a str,
    pub mime_type: &'a str,
    pub size_bytes: i64,
    pub sha256: &'a [u8],
    pub storage_key: &'a str,
}

pub struct DownloadsPlugin {
    pub pool: PgPool,
}

impl DownloadsPlugin {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl BoardwrightPlugin for DownloadsPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            id: "downloads",
            name: "Downloads & Resource Directory",
            version: "1.0.0",
            description: "Structured file and resource catalog with categories, version history, changelogs, EXIF-stripped screenshots, download counters, RBAC-scoped storage, and linked discussion topics.",
            default_enabled: false,
        }
    }

    fn migrations(&self) -> Vec<PluginMigration> {
        vec![PluginMigration {
            version: 1,
            sql: "CREATE TABLE IF NOT EXISTS plg_downloads_categories (
                id              BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                name            TEXT NOT NULL,
                slug            TEXT NOT NULL UNIQUE,
                description     TEXT NOT NULL DEFAULT '',
                linked_board_id BIGINT REFERENCES boards(id) ON DELETE SET NULL,
                sort_order      INTEGER NOT NULL DEFAULT 0,
                created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
            );

            CREATE TABLE IF NOT EXISTS plg_downloads_resources (
                id                  BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                category_id         BIGINT NOT NULL REFERENCES plg_downloads_categories(id) ON DELETE CASCADE,
                author_id           BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                title               TEXT NOT NULL,
                slug                TEXT NOT NULL,
                tagline             TEXT NOT NULL DEFAULT '',
                description_raw     TEXT NOT NULL DEFAULT '',
                description_html    TEXT NOT NULL DEFAULT '',
                discussion_topic_id BIGINT REFERENCES topics(id) ON DELETE SET NULL,
                latest_version      TEXT NOT NULL DEFAULT '',
                download_count      BIGINT NOT NULL DEFAULT 0,
                is_deleted          BOOLEAN NOT NULL DEFAULT FALSE,
                created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                updated_at          TIMESTAMPTZ NOT NULL DEFAULT NOW()
            );
            CREATE INDEX IF NOT EXISTS idx_plg_downloads_res_cat
                ON plg_downloads_resources (category_id, is_deleted, updated_at DESC);

            CREATE TABLE IF NOT EXISTS plg_downloads_versions (
                id             BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                resource_id    BIGINT NOT NULL REFERENCES plg_downloads_resources(id) ON DELETE CASCADE,
                version_label  TEXT NOT NULL,
                changelog_raw  TEXT NOT NULL DEFAULT '',
                changelog_html TEXT NOT NULL DEFAULT '',
                filename       TEXT NOT NULL,
                mime_type      TEXT NOT NULL,
                size_bytes     BIGINT NOT NULL CHECK (size_bytes >= 0),
                sha256         BYTEA NOT NULL,
                storage_key    TEXT NOT NULL,
                download_count BIGINT NOT NULL DEFAULT 0,
                uploader_id    BIGINT REFERENCES users(id) ON DELETE SET NULL,
                created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW()
            );
            CREATE INDEX IF NOT EXISTS idx_plg_downloads_ver_res
                ON plg_downloads_versions (resource_id, created_at DESC, id DESC);

            CREATE TABLE IF NOT EXISTS plg_downloads_screenshots (
                id          BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                resource_id BIGINT NOT NULL REFERENCES plg_downloads_resources(id) ON DELETE CASCADE,
                filename    TEXT NOT NULL,
                mime_type   TEXT NOT NULL,
                size_bytes  BIGINT NOT NULL CHECK (size_bytes >= 0),
                storage_key TEXT NOT NULL,
                caption     TEXT NOT NULL DEFAULT '',
                sort_order  INTEGER NOT NULL DEFAULT 0,
                created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
            );
            CREATE INDEX IF NOT EXISTS idx_plg_downloads_shots_res
                ON plg_downloads_screenshots (resource_id, sort_order ASC, id ASC);",
        }]
    }

    fn permissions(&self) -> Vec<PluginPermissionDef> {
        vec![PluginPermissionDef {
            key: "downloads.upload".to_string(),
            scope: PermissionScope::Global,
            description: "Submit resources and upload new versions to the Downloads Directory"
                .to_string(),
            default_member_effect: Some(PermissionEffect::Allow),
        }]
    }
}

/// Sanitizes a filename for safe Content-Disposition headers and BlobStore keys.
#[must_use]
pub fn sanitize_download_filename(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("resource.bin")
        .trim();
    let cleaned: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(120)
        .collect();
    if cleaned.is_empty() || cleaned.starts_with('.') {
        "resource.bin".to_string()
    } else {
        cleaned
    }
}

/// Renders Markdown description/changelog safely via `bw-bbcode` + `ammonia`.
#[must_use]
pub fn render_resource_markdown(raw: &str) -> String {
    render_markdown(raw, &RenderContext::default()).html
}

/// Checks whether a viewer with `allowed_boards` can access a category/resource anchored to `linked_board_id`.
#[must_use]
pub fn can_view_linked_board(linked_board_id: Option<i64>, allowed_boards: &[BoardId]) -> bool {
    match linked_board_id {
        None => true,
        Some(bid) => allowed_boards.contains(&BoardId(bid)),
    }
}

pub struct DownloadsRepo;

impl DownloadsRepo {
    pub async fn list_categories(pool: &PgPool) -> Result<Vec<DownloadCategoryRecord>, DbError> {
        let rows = sqlx::query_as::<_, DownloadCategoryRecord>(
            "SELECT id, name, slug, description, linked_board_id, sort_order, created_at
             FROM plg_downloads_categories
             ORDER BY sort_order ASC, id ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_category(
        pool: &PgPool,
        id: i64,
    ) -> Result<Option<DownloadCategoryRecord>, DbError> {
        let row = sqlx::query_as::<_, DownloadCategoryRecord>(
            "SELECT id, name, slug, description, linked_board_id, sort_order, created_at
             FROM plg_downloads_categories
             WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    pub async fn create_category(
        pool: &PgPool,
        name: &str,
        slug: &str,
        description: &str,
        linked_board_id: Option<BoardId>,
        sort_order: i32,
    ) -> Result<DownloadCategoryRecord, DbError> {
        let row = sqlx::query_as::<_, DownloadCategoryRecord>(
            "INSERT INTO plg_downloads_categories (name, slug, description, linked_board_id, sort_order)
             VALUES ($1, $2, $3, $4, $5)
             RETURNING id, name, slug, description, linked_board_id, sort_order, created_at",
        )
        .bind(name.trim())
        .bind(slug.trim())
        .bind(description.trim())
        .bind(linked_board_id.map(|b| b.0))
        .bind(sort_order)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    pub async fn delete_category(pool: &PgPool, id: i64) -> Result<u64, DbError> {
        let res = sqlx::query("DELETE FROM plg_downloads_categories WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected())
    }

    pub async fn list_resources_rbac(
        pool: &PgPool,
        allowed_boards: &[BoardId],
        category_id: Option<i64>,
        search_q: Option<&str>,
        sort: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<DownloadResourceSummary>, DbError> {
        let allowed_ids: Vec<i64> = allowed_boards.iter().map(|b| b.0).collect();
        let q_like = search_q
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.to_ascii_lowercase()));
        let sql: &'static str = match sort {
            "downloads" => {
                "SELECT r.id, r.category_id, c.name AS category_name, c.slug AS category_slug,
                        c.linked_board_id, r.author_id, u.display_name AS author_name,
                        r.title, r.slug, r.tagline, r.latest_version, r.download_count,
                        r.discussion_topic_id, r.updated_at, r.created_at
                 FROM plg_downloads_resources r
                 JOIN plg_downloads_categories c ON c.id = r.category_id
                 JOIN users u ON u.id = r.author_id
                 WHERE r.is_deleted = FALSE
                   AND (c.linked_board_id IS NULL OR c.linked_board_id = ANY($1))
                   AND ($2::bigint IS NULL OR r.category_id = $2)
                   AND ($3::text IS NULL OR LOWER(r.title) LIKE $3 OR LOWER(r.tagline) LIKE $3)
                 ORDER BY r.download_count DESC, r.updated_at DESC, r.id DESC
                 LIMIT $4 OFFSET $5"
            }
            "title" => {
                "SELECT r.id, r.category_id, c.name AS category_name, c.slug AS category_slug,
                        c.linked_board_id, r.author_id, u.display_name AS author_name,
                        r.title, r.slug, r.tagline, r.latest_version, r.download_count,
                        r.discussion_topic_id, r.updated_at, r.created_at
                 FROM plg_downloads_resources r
                 JOIN plg_downloads_categories c ON c.id = r.category_id
                 JOIN users u ON u.id = r.author_id
                 WHERE r.is_deleted = FALSE
                   AND (c.linked_board_id IS NULL OR c.linked_board_id = ANY($1))
                   AND ($2::bigint IS NULL OR r.category_id = $2)
                   AND ($3::text IS NULL OR LOWER(r.title) LIKE $3 OR LOWER(r.tagline) LIKE $3)
                 ORDER BY LOWER(r.title) ASC, r.id DESC
                 LIMIT $4 OFFSET $5"
            }
            _ => {
                "SELECT r.id, r.category_id, c.name AS category_name, c.slug AS category_slug,
                        c.linked_board_id, r.author_id, u.display_name AS author_name,
                        r.title, r.slug, r.tagline, r.latest_version, r.download_count,
                        r.discussion_topic_id, r.updated_at, r.created_at
                 FROM plg_downloads_resources r
                 JOIN plg_downloads_categories c ON c.id = r.category_id
                 JOIN users u ON u.id = r.author_id
                 WHERE r.is_deleted = FALSE
                   AND (c.linked_board_id IS NULL OR c.linked_board_id = ANY($1))
                   AND ($2::bigint IS NULL OR r.category_id = $2)
                   AND ($3::text IS NULL OR LOWER(r.title) LIKE $3 OR LOWER(r.tagline) LIKE $3)
                 ORDER BY r.updated_at DESC, r.id DESC
                 LIMIT $4 OFFSET $5"
            }
        };
        let rows = sqlx::query_as::<_, DownloadResourceSummary>(sql)
            .bind(&allowed_ids)
            .bind(category_id)
            .bind(q_like)
            .bind(limit.clamp(1, 100))
            .bind(offset.max(0))
            .fetch_all(pool)
            .await?;
        Ok(rows)
    }

    pub async fn get_resource(
        pool: &PgPool,
        resource_id: i64,
    ) -> Result<Option<DownloadResourceDetail>, DbError> {
        let row = sqlx::query_as::<_, DownloadResourceDetail>(
            "SELECT r.id, r.category_id, c.name AS category_name, c.linked_board_id,
                    r.author_id, u.display_name AS author_name,
                    r.title, r.slug, r.tagline, r.description_raw, r.description_html,
                    r.latest_version, r.download_count, r.discussion_topic_id,
                    r.is_deleted, r.updated_at, r.created_at
             FROM plg_downloads_resources r
             JOIN plg_downloads_categories c ON c.id = r.category_id
             JOIN users u ON u.id = r.author_id
             WHERE r.id = $1 AND r.is_deleted = FALSE",
        )
        .bind(resource_id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    pub async fn create_resource_with_version(
        pool: &PgPool,
        input: NewDownloadResourceInput<'_>,
    ) -> Result<(i64, DownloadVersionRecord), DbError> {
        let desc_html = render_resource_markdown(input.description_raw);
        let changelog_html = render_resource_markdown(input.changelog_raw);

        let mut tx = pool.begin().await?;
        let resource_id: i64 = sqlx::query_scalar(
            "INSERT INTO plg_downloads_resources (
                category_id, author_id, title, slug, tagline,
                description_raw, description_html, discussion_topic_id, latest_version
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             RETURNING id",
        )
        .bind(input.category_id)
        .bind(input.author_id.0)
        .bind(input.title.trim())
        .bind(input.slug.trim())
        .bind(input.tagline.trim())
        .bind(input.description_raw.trim())
        .bind(&desc_html)
        .bind(input.discussion_topic_id.map(|t| t.0))
        .bind(input.version_label.trim())
        .fetch_one(&mut *tx)
        .await?;

        let version = sqlx::query_as::<_, DownloadVersionRecord>(
            "INSERT INTO plg_downloads_versions (
                resource_id, version_label, changelog_raw, changelog_html,
                filename, mime_type, size_bytes, sha256, storage_key, uploader_id
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
             RETURNING id, resource_id, version_label, changelog_raw, changelog_html,
                       filename, mime_type, size_bytes, sha256, storage_key,
                       download_count, uploader_id, created_at",
        )
        .bind(resource_id)
        .bind(input.version_label.trim())
        .bind(input.changelog_raw.trim())
        .bind(&changelog_html)
        .bind(input.filename)
        .bind(input.mime_type)
        .bind(input.size_bytes)
        .bind(input.sha256)
        .bind(input.storage_key)
        .bind(input.author_id.0)
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok((resource_id, version))
    }

    pub async fn set_discussion_topic(
        pool: &PgPool,
        resource_id: i64,
        topic_id: TopicId,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE plg_downloads_resources SET discussion_topic_id = $2 WHERE id = $1")
            .bind(resource_id)
            .bind(topic_id.0)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn add_version(
        pool: &PgPool,
        input: NewDownloadVersionInput<'_>,
    ) -> Result<DownloadVersionRecord, DbError> {
        let changelog_html = render_resource_markdown(input.changelog_raw);
        let mut tx = pool.begin().await?;
        let ver = sqlx::query_as::<_, DownloadVersionRecord>(
            "INSERT INTO plg_downloads_versions (
                resource_id, version_label, changelog_raw, changelog_html,
                filename, mime_type, size_bytes, sha256, storage_key, uploader_id
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
             RETURNING id, resource_id, version_label, changelog_raw, changelog_html,
                       filename, mime_type, size_bytes, sha256, storage_key,
                       download_count, uploader_id, created_at",
        )
        .bind(input.resource_id)
        .bind(input.version_label.trim())
        .bind(input.changelog_raw.trim())
        .bind(&changelog_html)
        .bind(input.filename)
        .bind(input.mime_type)
        .bind(input.size_bytes)
        .bind(input.sha256)
        .bind(input.storage_key)
        .bind(input.uploader_id.0)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE plg_downloads_resources
             SET latest_version = $2, updated_at = NOW()
             WHERE id = $1",
        )
        .bind(input.resource_id)
        .bind(input.version_label.trim())
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(ver)
    }

    pub async fn list_versions(
        pool: &PgPool,
        resource_id: i64,
    ) -> Result<Vec<DownloadVersionRecord>, DbError> {
        let rows = sqlx::query_as::<_, DownloadVersionRecord>(
            "SELECT id, resource_id, version_label, changelog_raw, changelog_html,
                    filename, mime_type, size_bytes, sha256, storage_key,
                    download_count, uploader_id, created_at
             FROM plg_downloads_versions
             WHERE resource_id = $1
             ORDER BY created_at DESC, id DESC",
        )
        .bind(resource_id)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_version(
        pool: &PgPool,
        resource_id: i64,
        version_id: i64,
    ) -> Result<Option<DownloadVersionRecord>, DbError> {
        let row = sqlx::query_as::<_, DownloadVersionRecord>(
            "SELECT id, resource_id, version_label, changelog_raw, changelog_html,
                    filename, mime_type, size_bytes, sha256, storage_key,
                    download_count, uploader_id, created_at
             FROM plg_downloads_versions
             WHERE id = $1 AND resource_id = $2",
        )
        .bind(version_id)
        .bind(resource_id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    pub async fn record_download(
        pool: &PgPool,
        resource_id: i64,
        version_id: i64,
    ) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query(
            "UPDATE plg_downloads_versions SET download_count = download_count + 1 WHERE id = $1",
        )
        .bind(version_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE plg_downloads_resources SET download_count = download_count + 1 WHERE id = $1",
        )
        .bind(resource_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn soft_delete_resource(pool: &PgPool, resource_id: i64) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE plg_downloads_resources SET is_deleted = TRUE, updated_at = NOW() WHERE id = $1",
        )
        .bind(resource_id)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn add_screenshot(
        pool: &PgPool,
        resource_id: i64,
        filename: &str,
        mime_type: &str,
        size_bytes: i64,
        storage_key: &str,
        caption: &str,
    ) -> Result<DownloadScreenshotRecord, DbError> {
        let row = sqlx::query_as::<_, DownloadScreenshotRecord>(
            "INSERT INTO plg_downloads_screenshots (
                resource_id, filename, mime_type, size_bytes, storage_key, caption
             )
             VALUES ($1, $2, $3, $4, $5, $6)
             RETURNING id, resource_id, filename, mime_type, size_bytes, storage_key,
                       caption, sort_order, created_at",
        )
        .bind(resource_id)
        .bind(filename)
        .bind(mime_type)
        .bind(size_bytes)
        .bind(storage_key)
        .bind(caption.trim().chars().take(200).collect::<String>())
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    pub async fn list_screenshots(
        pool: &PgPool,
        resource_id: i64,
    ) -> Result<Vec<DownloadScreenshotRecord>, DbError> {
        let rows = sqlx::query_as::<_, DownloadScreenshotRecord>(
            "SELECT id, resource_id, filename, mime_type, size_bytes, storage_key,
                    caption, sort_order, created_at
             FROM plg_downloads_screenshots
             WHERE resource_id = $1
             ORDER BY sort_order ASC, id ASC",
        )
        .bind(resource_id)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_screenshot(
        pool: &PgPool,
        screenshot_id: i64,
    ) -> Result<Option<DownloadScreenshotRecord>, DbError> {
        let row = sqlx::query_as::<_, DownloadScreenshotRecord>(
            "SELECT id, resource_id, filename, mime_type, size_bytes, storage_key,
                    caption, sort_order, created_at
             FROM plg_downloads_screenshots
             WHERE id = $1",
        )
        .bind(screenshot_id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_filenames_and_prevents_path_traversal() {
        assert_eq!(
            sanitize_download_filename("../../etc/passwd"),
            "passwd".to_string()
        );
        assert_eq!(
            sanitize_download_filename("firmware-v1.2_rc1.zip"),
            "firmware-v1.2_rc1.zip".to_string()
        );
        assert_eq!(
            sanitize_download_filename("..."),
            "resource.bin".to_string()
        );
    }

    #[test]
    fn renders_markdown_safely_with_ammonia() {
        let html = render_resource_markdown("**v1.2** <script>alert(1)</script>");
        assert!(html.contains("<strong>v1.2</strong>"));
        assert!(!html.contains("<script>"));
    }

    #[test]
    fn rbac_helper_gates_linked_board_categories() {
        assert!(can_view_linked_board(None, &[]));
        assert!(can_view_linked_board(Some(5), &[BoardId(5)]));
        assert!(!can_view_linked_board(Some(5), &[BoardId(1), BoardId(2)]));
    }
}
