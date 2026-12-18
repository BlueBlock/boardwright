//! First-party `bw-gallery` plugin (`PLG-005`):
//! Opt-in Site-Wide Photo/Media Gallery & Member Albums with strict RBAC filtering on
//! aggregated thread attachments, album visibility controls (`public` / `members` / `private`),
//! optional captions & tags, lightbox browsing, and mandatory automatic EXIF/GPS metadata stripping.

use std::collections::BTreeSet;

use async_trait::async_trait;
use bw_core::plugin::{BoardwrightPlugin, PluginMetadata, PluginMigration, PluginPermissionDef};
use bw_core::rbac::{PermissionEffect, PermissionScope};
use bw_core::types::{BoardId, UserId};
use bw_db::error::DbError;
use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct GalleryAlbumRecord {
    pub id: i64,
    pub owner_id: i64,
    pub owner_name: String,
    pub owner_username: String,
    pub title: String,
    pub slug: String,
    pub description: String,
    pub visibility: String,
    pub item_count: i32,
    pub cover_item_id: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct GalleryItemRecord {
    pub id: i64,
    pub album_id: i64,
    pub album_title: String,
    pub album_visibility: String,
    pub album_owner_id: i64,
    pub uploader_id: i64,
    pub uploader_name: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub storage_key: String,
    pub caption: String,
    pub tags: Vec<String>,
    pub exif_stripped: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ThreadMediaRecord {
    pub attachment_id: i64,
    pub post_id: i64,
    pub topic_id: i64,
    pub topic_title: String,
    pub topic_slug: String,
    pub board_id: i64,
    pub board_name: String,
    pub author_name: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewGalleryItemInput<'a> {
    pub album_id: i64,
    pub uploader_id: UserId,
    pub filename: &'a str,
    pub mime_type: &'a str,
    pub size_bytes: i64,
    pub sha256: &'a [u8],
    pub storage_key: &'a str,
    pub caption: &'a str,
    pub tags: &'a [String],
}

pub struct GalleryPlugin {
    pub pool: PgPool,
}

impl GalleryPlugin {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl BoardwrightPlugin for GalleryPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            id: "gallery",
            name: "Site-Wide Media Gallery & Member Albums",
            version: "1.0.0",
            description: "Browsable site-wide photo gallery aggregating RBAC-filtered thread attachments plus member albums with lightbox, captions/tags, and strict EXIF/GPS stripping.",
            default_enabled: false,
        }
    }

    fn migrations(&self) -> Vec<PluginMigration> {
        vec![PluginMigration {
            version: 1,
            sql: "CREATE TABLE IF NOT EXISTS plg_gallery_albums (
                id          BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                owner_id    BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                title       TEXT NOT NULL,
                slug        TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                visibility  TEXT NOT NULL DEFAULT 'public' CHECK (visibility IN ('public', 'members', 'private')),
                item_count  INTEGER NOT NULL DEFAULT 0 CHECK (item_count >= 0),
                created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                updated_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
            );
            CREATE INDEX IF NOT EXISTS idx_plg_gallery_albums_owner
                ON plg_gallery_albums (owner_id, updated_at DESC);

            CREATE TABLE IF NOT EXISTS plg_gallery_items (
                id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                album_id      BIGINT NOT NULL REFERENCES plg_gallery_albums(id) ON DELETE CASCADE,
                uploader_id   BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                filename      TEXT NOT NULL,
                mime_type     TEXT NOT NULL,
                size_bytes    BIGINT NOT NULL CHECK (size_bytes >= 0),
                sha256        BYTEA NOT NULL,
                storage_key   TEXT NOT NULL,
                caption       TEXT NOT NULL DEFAULT '',
                tags          TEXT[] NOT NULL DEFAULT '{}',
                exif_stripped BOOLEAN NOT NULL DEFAULT TRUE,
                created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
            );
            CREATE INDEX IF NOT EXISTS idx_plg_gallery_items_album
                ON plg_gallery_items (album_id, created_at DESC, id DESC);
            CREATE INDEX IF NOT EXISTS idx_plg_gallery_items_tags
                ON plg_gallery_items USING GIN (tags);",
        }]
    }

    fn permissions(&self) -> Vec<PluginPermissionDef> {
        vec![PluginPermissionDef {
            key: "gallery.upload".to_string(),
            scope: PermissionScope::Global,
            description: "Create personal photo albums and upload images to the Gallery"
                .to_string(),
            default_member_effect: Some(PermissionEffect::Allow),
        }]
    }
}

/// Normalizes album visibility (`public`, `members`, `private`).
#[must_use]
pub fn normalize_visibility(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "members" => "members",
        "private" => "private",
        _ => "public",
    }
}

/// Parses comma/space-separated tags into up to 8 lowercase clean slugs.
#[must_use]
pub fn parse_gallery_tags(raw: &str) -> Vec<String> {
    let mut set = BTreeSet::new();
    for tok in raw.split([',', ';', '\n']) {
        let cleaned: String = tok
            .trim()
            .trim_start_matches('#')
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .take(32)
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if !cleaned.is_empty() {
            set.insert(cleaned);
            if set.len() >= 8 {
                break;
            }
        }
    }
    set.into_iter().collect()
}

/// Checks whether a viewer can view an album given its visibility and ownership.
#[must_use]
pub fn can_view_album_visibility(
    visibility: &str,
    owner_id: i64,
    viewer_id: Option<i64>,
    is_staff: bool,
) -> bool {
    match visibility {
        "public" => true,
        "members" => viewer_id.is_some(),
        "private" => is_staff || viewer_id == Some(owner_id),
        _ => false,
    }
}

pub struct GalleryRepo;

impl GalleryRepo {
    /// Aggregates image attachments from approved, non-deleted forum posts strictly filtered by
    /// the viewer's `allowed_boards` so restricted-board photos never leak.
    pub async fn list_thread_photos_rbac(
        pool: &PgPool,
        allowed_boards: &[BoardId],
        search_q: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ThreadMediaRecord>, DbError> {
        if allowed_boards.is_empty() {
            return Ok(Vec::new());
        }
        let allowed_ids: Vec<i64> = allowed_boards.iter().map(|b| b.0).collect();
        let q_like = search_q
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.to_ascii_lowercase()));

        let rows = sqlx::query_as::<_, ThreadMediaRecord>(
            "SELECT a.id AS attachment_id, p.id AS post_id, t.id AS topic_id,
                    t.title AS topic_title, t.slug AS topic_slug,
                    b.id AS board_id, b.name AS board_name,
                    p.author_name_snapshot AS author_name,
                    a.filename, a.mime_type, a.size_bytes, a.created_at
             FROM attachments a
             JOIN posts p ON p.id = a.post_id
             JOIN topics t ON t.id = p.topic_id
             JOIN boards b ON b.id = p.board_id
             WHERE a.post_id IS NOT NULL
               AND a.is_avatar = FALSE
               AND a.mime_type IN ('image/jpeg', 'image/png', 'image/webp', 'image/gif')
               AND p.board_id = ANY($1)
               AND p.deleted_at IS NULL AND p.is_approved = TRUE
               AND t.deleted_at IS NULL AND t.is_approved = TRUE
               AND ($2::text IS NULL OR LOWER(t.title) LIKE $2 OR LOWER(a.filename) LIKE $2)
             ORDER BY a.created_at DESC, a.id DESC
             LIMIT $3 OFFSET $4",
        )
        .bind(&allowed_ids)
        .bind(q_like)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn list_visible_albums(
        pool: &PgPool,
        viewer_id: Option<i64>,
        is_staff: bool,
        search_q: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<GalleryAlbumRecord>, DbError> {
        let q_like = search_q
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.to_ascii_lowercase()));

        let rows = sqlx::query_as::<_, GalleryAlbumRecord>(
            "SELECT a.id, a.owner_id, u.display_name AS owner_name, u.username AS owner_username,
                    a.title, a.slug, a.description, a.visibility, a.item_count,
                    (SELECT i.id FROM plg_gallery_items i WHERE i.album_id = a.id ORDER BY i.created_at DESC, i.id DESC LIMIT 1) AS cover_item_id,
                    a.created_at, a.updated_at
             FROM plg_gallery_albums a
             JOIN users u ON u.id = a.owner_id
             WHERE (
                    a.visibility = 'public'
                    OR ($1::bigint IS NOT NULL AND a.visibility = 'members')
                    OR ($2::boolean = TRUE)
                    OR ($1::bigint IS NOT NULL AND a.owner_id = $1)
                   )
               AND ($3::text IS NULL OR LOWER(a.title) LIKE $3 OR LOWER(a.description) LIKE $3)
             ORDER BY a.updated_at DESC, a.id DESC
             LIMIT $4 OFFSET $5",
        )
        .bind(viewer_id)
        .bind(is_staff)
        .bind(q_like)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn list_visible_items(
        pool: &PgPool,
        viewer_id: Option<i64>,
        is_staff: bool,
        tag_filter: Option<&str>,
        search_q: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<GalleryItemRecord>, DbError> {
        let tag_clean = tag_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let q_like = search_q
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.to_ascii_lowercase()));

        let rows = sqlx::query_as::<_, GalleryItemRecord>(
            "SELECT i.id, i.album_id, a.title AS album_title, a.visibility AS album_visibility,
                    a.owner_id AS album_owner_id, i.uploader_id, u.display_name AS uploader_name,
                    i.filename, i.mime_type, i.size_bytes, i.storage_key,
                    i.caption, i.tags, i.exif_stripped, i.created_at
             FROM plg_gallery_items i
             JOIN plg_gallery_albums a ON a.id = i.album_id
             JOIN users u ON u.id = i.uploader_id
             WHERE (
                    a.visibility = 'public'
                    OR ($1::bigint IS NOT NULL AND a.visibility = 'members')
                    OR ($2::boolean = TRUE)
                    OR ($1::bigint IS NOT NULL AND a.owner_id = $1)
                   )
               AND ($3::text IS NULL OR $3 = ANY(i.tags))
               AND ($4::text IS NULL OR LOWER(i.caption) LIKE $4 OR LOWER(i.filename) LIKE $4 OR LOWER(a.title) LIKE $4)
             ORDER BY i.created_at DESC, i.id DESC
             LIMIT $5 OFFSET $6",
        )
        .bind(viewer_id)
        .bind(is_staff)
        .bind(tag_clean)
        .bind(q_like)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_album(
        pool: &PgPool,
        album_id: i64,
    ) -> Result<Option<GalleryAlbumRecord>, DbError> {
        let row = sqlx::query_as::<_, GalleryAlbumRecord>(
            "SELECT a.id, a.owner_id, u.display_name AS owner_name, u.username AS owner_username,
                    a.title, a.slug, a.description, a.visibility, a.item_count,
                    (SELECT i.id FROM plg_gallery_items i WHERE i.album_id = a.id ORDER BY i.created_at DESC, i.id DESC LIMIT 1) AS cover_item_id,
                    a.created_at, a.updated_at
             FROM plg_gallery_albums a
             JOIN users u ON u.id = a.owner_id
             WHERE a.id = $1",
        )
        .bind(album_id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    pub async fn create_album(
        pool: &PgPool,
        owner_id: UserId,
        title: &str,
        slug: &str,
        description: &str,
        visibility: &str,
    ) -> Result<i64, DbError> {
        let vis = normalize_visibility(visibility);
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO plg_gallery_albums (owner_id, title, slug, description, visibility)
             VALUES ($1, $2, $3, $4, $5)
             RETURNING id",
        )
        .bind(owner_id.0)
        .bind(title.trim().chars().take(120).collect::<String>())
        .bind(slug.trim())
        .bind(description.trim().chars().take(600).collect::<String>())
        .bind(vis)
        .fetch_one(pool)
        .await?;
        Ok(id)
    }

    pub async fn delete_album(pool: &PgPool, album_id: i64) -> Result<Vec<String>, DbError> {
        let keys: Vec<String> =
            sqlx::query_scalar("SELECT storage_key FROM plg_gallery_items WHERE album_id = $1")
                .bind(album_id)
                .fetch_all(pool)
                .await?;
        sqlx::query("DELETE FROM plg_gallery_albums WHERE id = $1")
            .bind(album_id)
            .execute(pool)
            .await?;
        Ok(keys)
    }

    pub async fn add_item(pool: &PgPool, input: NewGalleryItemInput<'_>) -> Result<i64, DbError> {
        let mut tx = pool.begin().await?;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO plg_gallery_items (
                album_id, uploader_id, filename, mime_type, size_bytes,
                sha256, storage_key, caption, tags, exif_stripped
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, TRUE)
             RETURNING id",
        )
        .bind(input.album_id)
        .bind(input.uploader_id.0)
        .bind(input.filename)
        .bind(input.mime_type)
        .bind(input.size_bytes)
        .bind(input.sha256)
        .bind(input.storage_key)
        .bind(input.caption.trim().chars().take(240).collect::<String>())
        .bind(input.tags)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE plg_gallery_albums
             SET item_count = item_count + 1, updated_at = NOW()
             WHERE id = $1",
        )
        .bind(input.album_id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(id)
    }

    pub async fn list_album_items(
        pool: &PgPool,
        album_id: i64,
    ) -> Result<Vec<GalleryItemRecord>, DbError> {
        let rows = sqlx::query_as::<_, GalleryItemRecord>(
            "SELECT i.id, i.album_id, a.title AS album_title, a.visibility AS album_visibility,
                    a.owner_id AS album_owner_id, i.uploader_id, u.display_name AS uploader_name,
                    i.filename, i.mime_type, i.size_bytes, i.storage_key,
                    i.caption, i.tags, i.exif_stripped, i.created_at
             FROM plg_gallery_items i
             JOIN plg_gallery_albums a ON a.id = i.album_id
             JOIN users u ON u.id = i.uploader_id
             WHERE i.album_id = $1
             ORDER BY i.created_at DESC, i.id DESC",
        )
        .bind(album_id)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_item(
        pool: &PgPool,
        item_id: i64,
    ) -> Result<Option<GalleryItemRecord>, DbError> {
        let row = sqlx::query_as::<_, GalleryItemRecord>(
            "SELECT i.id, i.album_id, a.title AS album_title, a.visibility AS album_visibility,
                    a.owner_id AS album_owner_id, i.uploader_id, u.display_name AS uploader_name,
                    i.filename, i.mime_type, i.size_bytes, i.storage_key,
                    i.caption, i.tags, i.exif_stripped, i.created_at
             FROM plg_gallery_items i
             JOIN plg_gallery_albums a ON a.id = i.album_id
             JOIN users u ON u.id = i.uploader_id
             WHERE i.id = $1",
        )
        .bind(item_id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    pub async fn delete_item(
        pool: &PgPool,
        item_id: i64,
    ) -> Result<Option<(i64, String)>, DbError> {
        let mut tx = pool.begin().await?;
        let deleted: Option<(i64, String)> = sqlx::query_as(
            "DELETE FROM plg_gallery_items WHERE id = $1 RETURNING album_id, storage_key",
        )
        .bind(item_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((album_id, _)) = &deleted {
            sqlx::query(
                "UPDATE plg_gallery_albums
                 SET item_count = GREATEST(item_count - 1, 0), updated_at = NOW()
                 WHERE id = $1",
            )
            .bind(*album_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(deleted)
    }

    pub async fn stats_summary(pool: &PgPool) -> Result<(i64, i64), DbError> {
        let albums: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM plg_gallery_albums")
            .fetch_one(pool)
            .await?;
        let items: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM plg_gallery_items")
            .fetch_one(pool)
            .await?;
        Ok((albums, items))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_clean_deduped_tags() {
        let tags = parse_gallery_tags("#Rust, homelab, 3D-Print, rust, <script>bad</script>");
        assert!(tags.contains(&"rust".to_string()));
        assert!(tags.contains(&"homelab".to_string()));
        assert!(tags.contains(&"3d-print".to_string()));
        assert!(tags.iter().all(|t| !t.contains('<')));
    }

    #[test]
    fn enforces_album_visibility_matrix() {
        assert!(can_view_album_visibility("public", 10, None, false));
        assert!(!can_view_album_visibility("members", 10, None, false));
        assert!(can_view_album_visibility("members", 10, Some(22), false));
        assert!(!can_view_album_visibility("private", 10, Some(22), false));
        assert!(can_view_album_visibility("private", 10, Some(10), false));
        assert!(can_view_album_visibility("private", 10, Some(1), true));
    }
}
