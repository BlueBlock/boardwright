//! PostgreSQL repository for Custom Markdown Pages & Admin Navigation Menu Editor (`BP-056`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};

use crate::error::DbError;
use crate::settings::SettingsRepo;

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct CustomPageRecord {
    pub id: i64,
    pub slug: String,
    pub title: String,
    pub body_raw: String,
    pub body_html_cache: String,
    pub visibility: String,
    pub pin_header: bool,
    pub pin_footer: bool,
    pub sort_order: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CustomNavLink {
    pub label: String,
    pub url: String,
    /// `header` or `footer`
    #[serde(default = "default_placement")]
    pub placement: String,
    #[serde(default)]
    pub open_new_tab: bool,
}

fn default_placement() -> String {
    "header".to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NavMenuConfig {
    #[serde(default)]
    pub custom_links: Vec<CustomNavLink>,
    /// Built-in nav item keys to hide: e.g. `recent`, `search`, `members`, `watched`
    #[serde(default)]
    pub hidden_items: Vec<String>,
}

pub fn validate_page_slug(raw: &str) -> Result<String, DbError> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.is_empty() || clean.len() > 80 {
        return Err(DbError::InvalidInput(
            "Page slug must be 1–80 characters.".to_string(),
        ));
    }
    if !clean
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || clean.starts_with('-')
        || clean.ends_with('-')
    {
        return Err(DbError::InvalidInput(
            "Page slug may only contain lowercase letters, numbers, and hyphens.".to_string(),
        ));
    }
    Ok(clean)
}

pub fn validate_nav_link_url(raw: &str) -> Result<String, DbError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 300 || trimmed.chars().any(char::is_control) {
        return Err(DbError::InvalidInput(
            "Navigation URL cannot be empty or contain control characters.".to_string(),
        ));
    }
    if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        return Ok(trimmed.to_string());
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        return Ok(trimmed.to_string());
    }
    Err(DbError::InvalidInput(
        "Navigation URL must start with /, https://, or http://.".to_string(),
    ))
}

pub struct CustomPagesRepo;

impl CustomPagesRepo {
    pub async fn list_all(pool: &PgPool) -> Result<Vec<CustomPageRecord>, DbError> {
        let rows = sqlx::query_as::<_, CustomPageRecord>(
            "SELECT id, slug, title, body_raw, body_html_cache, visibility,
                    pin_header, pin_footer, sort_order, created_at, updated_at
             FROM custom_pages
             ORDER BY sort_order ASC, id ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn list_pinned_for_viewer(
        pool: &PgPool,
        is_authenticated: bool,
        is_staff: bool,
    ) -> Result<Vec<CustomPageRecord>, DbError> {
        let rows = sqlx::query_as::<_, CustomPageRecord>(
            "SELECT id, slug, title, body_raw, body_html_cache, visibility,
                    pin_header, pin_footer, sort_order, created_at, updated_at
             FROM custom_pages
             WHERE (pin_header = TRUE OR pin_footer = TRUE)
               AND (
                    visibility = 'public'
                 OR ($1 AND visibility = 'members_only')
                 OR ($2 AND visibility = 'staff_only')
               )
             ORDER BY sort_order ASC, id ASC",
        )
        .bind(is_authenticated)
        .bind(is_staff)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_by_slug(
        pool: &PgPool,
        slug: &str,
    ) -> Result<Option<CustomPageRecord>, DbError> {
        let row = sqlx::query_as::<_, CustomPageRecord>(
            "SELECT id, slug, title, body_raw, body_html_cache, visibility,
                    pin_header, pin_footer, sort_order, created_at, updated_at
             FROM custom_pages
             WHERE slug = $1",
        )
        .bind(slug.trim().to_ascii_lowercase())
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_page(
        pool: &PgPool,
        slug: &str,
        title: &str,
        body_raw: &str,
        body_html_cache: &str,
        visibility: &str,
        pin_header: bool,
        pin_footer: bool,
        sort_order: i32,
    ) -> Result<CustomPageRecord, DbError> {
        let clean_slug = validate_page_slug(slug)?;
        let clean_title = title.trim();
        if clean_title.is_empty() {
            return Err(DbError::InvalidInput(
                "Page title cannot be empty.".to_string(),
            ));
        }
        let vis = normalize_visibility(visibility);
        let row = sqlx::query_as::<_, CustomPageRecord>(
            "INSERT INTO custom_pages (
                slug, title, body_raw, body_html_cache, visibility, pin_header, pin_footer, sort_order
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             RETURNING id, slug, title, body_raw, body_html_cache, visibility,
                       pin_header, pin_footer, sort_order, created_at, updated_at",
        )
        .bind(clean_slug)
        .bind(clean_title)
        .bind(body_raw)
        .bind(body_html_cache)
        .bind(vis)
        .bind(pin_header)
        .bind(pin_footer)
        .bind(sort_order)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_page(
        pool: &PgPool,
        id: i64,
        slug: &str,
        title: &str,
        body_raw: &str,
        body_html_cache: &str,
        visibility: &str,
        pin_header: bool,
        pin_footer: bool,
        sort_order: i32,
    ) -> Result<(), DbError> {
        let clean_slug = validate_page_slug(slug)?;
        let clean_title = title.trim();
        if clean_title.is_empty() {
            return Err(DbError::InvalidInput(
                "Page title cannot be empty.".to_string(),
            ));
        }
        let vis = normalize_visibility(visibility);
        sqlx::query(
            "UPDATE custom_pages
             SET slug = $2, title = $3, body_raw = $4, body_html_cache = $5,
                 visibility = $6, pin_header = $7, pin_footer = $8, sort_order = $9,
                 updated_at = NOW()
             WHERE id = $1",
        )
        .bind(id)
        .bind(clean_slug)
        .bind(clean_title)
        .bind(body_raw)
        .bind(body_html_cache)
        .bind(vis)
        .bind(pin_header)
        .bind(pin_footer)
        .bind(sort_order)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn delete_page(pool: &PgPool, id: i64) -> Result<(), DbError> {
        sqlx::query("DELETE FROM custom_pages WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn load_nav_config(pool: &PgPool) -> Result<NavMenuConfig, DbError> {
        let links_val = SettingsRepo::get_raw(pool, "nav.custom_links")
            .await?
            .unwrap_or_else(|| serde_json::json!([]));
        let hidden_val = SettingsRepo::get_raw(pool, "nav.hidden_items")
            .await?
            .unwrap_or_else(|| serde_json::json!([]));
        let custom_links: Vec<CustomNavLink> =
            serde_json::from_value(links_val).unwrap_or_default();
        let hidden_items: Vec<String> = serde_json::from_value(hidden_val).unwrap_or_default();
        Ok(NavMenuConfig {
            custom_links,
            hidden_items,
        })
    }

    pub async fn save_nav_config(
        pool: &PgPool,
        cfg: &NavMenuConfig,
        actor_id: Option<bw_core::types::UserId>,
    ) -> Result<(), DbError> {
        let mut clean_links = Vec::with_capacity(cfg.custom_links.len());
        for link in &cfg.custom_links {
            let label = link.label.trim();
            if label.is_empty() {
                continue;
            }
            let url = validate_nav_link_url(&link.url)?;
            let placement = if link.placement.eq_ignore_ascii_case("footer") {
                "footer".to_string()
            } else {
                "header".to_string()
            };
            clean_links.push(CustomNavLink {
                label: label.chars().take(60).collect(),
                url,
                placement,
                open_new_tab: link.open_new_tab,
            });
        }
        let clean_hidden: Vec<String> = cfg
            .hidden_items
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| matches!(s.as_str(), "recent" | "search" | "members" | "watched"))
            .collect();
        SettingsRepo::set_raw(
            pool,
            "nav.custom_links",
            serde_json::to_value(&clean_links).unwrap_or_else(|_| serde_json::json!([])),
            actor_id,
        )
        .await?;
        SettingsRepo::set_raw(
            pool,
            "nav.hidden_items",
            serde_json::to_value(&clean_hidden).unwrap_or_else(|_| serde_json::json!([])),
            actor_id,
        )
        .await?;
        Ok(())
    }
}

fn normalize_visibility(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "members_only" => "members_only",
        "staff_only" => "staff_only",
        _ => "public",
    }
}
