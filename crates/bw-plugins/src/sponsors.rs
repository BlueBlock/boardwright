//! First-party `bw-sponsors` plugin (`PLG-006`):
//! Privacy-first self-hosted sponsor & banner slots with per-group exemptions and
//! optional local-only impression/click counters.
//!
//! Hard privacy invariants (`NON_GOALS.md` #6 & #8):
//! - Zero third-party ad-network scripts, iframes, tracking pixels, or external CDNs.
//! - Zero cross-site tracking, cookies, or IP/user-agent click logging.
//! - Zero AdBlock-nag walls or interstitial overlays.
//! - Self-hosted uploaded banner images are magic-byte validated and EXIF/GPS stripped.

use async_trait::async_trait;
use bw_core::plugin::{BoardwrightPlugin, PluginMetadata, PluginMigration, SlotContext, UiSlot};
use bw_db::error::DbError;
use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};
use url::Url;

#[derive(Debug, Clone, FromRow)]
pub struct SponsorBannerRecord {
    pub id: i64,
    pub title: String,
    pub slot_key: String,
    pub body_text: String,
    pub cta_label: String,
    pub target_url: String,
    pub image_blob_key: Option<String>,
    pub image_mime: Option<String>,
    pub alt_text: String,
    pub exempt_group_ids: Vec<i64>,
    pub enabled: bool,
    pub track_counters: bool,
    pub impression_count: i64,
    pub click_count: i64,
    pub sort_order: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewSponsorBannerInput<'a> {
    pub title: &'a str,
    pub slot_key: &'a str,
    pub body_text: &'a str,
    pub cta_label: &'a str,
    pub target_url: &'a str,
    pub image_blob_key: Option<&'a str>,
    pub image_mime: Option<&'a str>,
    pub alt_text: &'a str,
    pub exempt_group_ids: &'a [i64],
    pub track_counters: bool,
    pub sort_order: i32,
}

pub struct SponsorsPlugin {
    pub pool: PgPool,
}

impl SponsorsPlugin {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl BoardwrightPlugin for SponsorsPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            id: "sponsors",
            name: "Privacy-First Sponsor & Banner Slots",
            version: "1.0.0",
            description: "Self-hosted sponsor banners in header, footer, and between-posts slots with group exemptions and local-only counters (zero external ad scripts or tracking).",
            default_enabled: false,
        }
    }

    fn migrations(&self) -> Vec<PluginMigration> {
        vec![PluginMigration {
            version: 1,
            sql: "CREATE TABLE IF NOT EXISTS plg_sponsors_banners (
                id               BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                title            TEXT NOT NULL,
                slot_key         TEXT NOT NULL CHECK (slot_key IN ('header', 'footer', 'between_posts')),
                body_text        TEXT NOT NULL DEFAULT '',
                cta_label        TEXT NOT NULL DEFAULT '',
                target_url       TEXT NOT NULL,
                image_blob_key   TEXT,
                image_mime       TEXT,
                alt_text         TEXT NOT NULL DEFAULT '',
                exempt_group_ids BIGINT[] NOT NULL DEFAULT '{}',
                enabled          BOOLEAN NOT NULL DEFAULT TRUE,
                track_counters   BOOLEAN NOT NULL DEFAULT TRUE,
                impression_count BIGINT NOT NULL DEFAULT 0,
                click_count      BIGINT NOT NULL DEFAULT 0,
                sort_order       INTEGER NOT NULL DEFAULT 0,
                created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                updated_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
            );
            CREATE INDEX IF NOT EXISTS idx_plg_sponsors_slot_enabled
                ON plg_sponsors_banners (slot_key, enabled, sort_order, id);",
        }]
    }

    async fn render_slot(
        &self,
        slot: UiSlot,
        ctx: &SlotContext,
    ) -> Result<Option<String>, bw_core::plugin::PluginError> {
        let slot_key = match slot {
            UiSlot::BoardIndexPanel => "header",
            UiSlot::FooterSlot => "footer",
            _ => return Ok(None),
        };
        let viewer_groups: Vec<i64> = ctx
            .extra
            .get("viewer_group_ids")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|x| x.as_i64()).collect())
            .unwrap_or_default();

        let banners = SponsorsRepo::list_visible_for_slot(&self.pool, slot_key, &viewer_groups)
            .await
            .map_err(|e| bw_core::plugin::PluginError::Execution(e.to_string()))?;
        if banners.is_empty() {
            return Ok(None);
        }
        let mut html = String::new();
        for b in &banners {
            html.push_str(&render_banner_html(b, ""));
        }
        Ok(Some(html))
    }
}

/// Validates a sponsor target URL: allows only `https://`, `http://`, or safe relative `/...` paths.
#[must_use]
pub fn validate_sponsor_target_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        return Some(trimmed.to_string());
    }
    match Url::parse(trimmed) {
        Ok(u) if matches!(u.scheme(), "https" | "http") => Some(u.to_string()),
        _ => None,
    }
}

/// Validates a slot key.
#[must_use]
pub fn normalize_slot_key(raw: &str) -> Option<&'static str> {
    match raw.trim() {
        "header" => Some("header"),
        "footer" => Some("footer"),
        "between_posts" => Some("between_posts"),
        _ => None,
    }
}

/// Returns true if a viewer holding `viewer_group_ids` is exempt from seeing `banner`.
#[must_use]
pub fn is_viewer_exempt(banner: &SponsorBannerRecord, viewer_group_ids: &[i64]) -> bool {
    if banner.exempt_group_ids.is_empty() || viewer_group_ids.is_empty() {
        return false;
    }
    viewer_group_ids
        .iter()
        .any(|gid| banner.exempt_group_ids.contains(gid))
}

/// Builds a pure zero-CDN, zero-script HTML snippet for a single sponsor banner.
#[must_use]
pub fn render_banner_html(banner: &SponsorBannerRecord, base_path: &str) -> String {
    let base = base_path.trim_end_matches('/');
    let href = if banner.track_counters {
        format!("{base}/plugins/sponsors/go/{}", banner.id)
    } else if banner.target_url.starts_with('/') {
        format!("{base}{}", banner.target_url)
    } else {
        banner.target_url.clone()
    };
    let external =
        banner.target_url.starts_with("http://") || banner.target_url.starts_with("https://");
    let rel_attr = if external {
        r#" target="_blank" rel="noopener noreferrer sponsored""#
    } else {
        ""
    };
    let img_html = if banner.image_blob_key.is_some() {
        let alt = escape_html(if banner.alt_text.is_empty() {
            &banner.title
        } else {
            &banner.alt_text
        });
        format!(
            r#"<img class="bw-sponsor-img" src="{base}/plugins/sponsors/media/{}" alt="{alt}" loading="lazy">"#,
            banner.id
        )
    } else {
        String::new()
    };
    let cta = if banner.cta_label.trim().is_empty() {
        "Learn more"
    } else {
        banner.cta_label.trim()
    };
    format!(
        r#"<aside class="bw-sponsor-banner bw-sponsor-banner--{slot}" aria-label="Community sponsor"><span class="bw-sponsor-tag">Sponsor</span><a class="bw-sponsor-link" href="{href}"{rel}>{img}<span class="bw-sponsor-copy"><strong class="bw-sponsor-title">{title}</strong>{body}</span><span class="bw-btn bw-btn--sm bw-sponsor-cta">{cta}</span></a></aside>"#,
        slot = escape_html(&banner.slot_key),
        href = escape_html(&href),
        rel = rel_attr,
        img = img_html,
        title = escape_html(&banner.title),
        body = if banner.body_text.trim().is_empty() {
            String::new()
        } else {
            format!(
                r#"<span class="bw-sponsor-body">{}</span>"#,
                escape_html(banner.body_text.trim())
            )
        },
        cta = escape_html(cta),
    )
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub struct SponsorsRepo;

impl SponsorsRepo {
    pub async fn list_all(pool: &PgPool) -> Result<Vec<SponsorBannerRecord>, DbError> {
        let rows = sqlx::query_as::<_, SponsorBannerRecord>(
            "SELECT id, title, slot_key, body_text, cta_label, target_url,
                    image_blob_key, image_mime, alt_text, exempt_group_ids,
                    enabled, track_counters, impression_count, click_count,
                    sort_order, created_at, updated_at
             FROM plg_sponsors_banners
             ORDER BY slot_key ASC, sort_order ASC, id ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_by_id(pool: &PgPool, id: i64) -> Result<Option<SponsorBannerRecord>, DbError> {
        let row = sqlx::query_as::<_, SponsorBannerRecord>(
            "SELECT id, title, slot_key, body_text, cta_label, target_url,
                    image_blob_key, image_mime, alt_text, exempt_group_ids,
                    enabled, track_counters, impression_count, click_count,
                    sort_order, created_at, updated_at
             FROM plg_sponsors_banners
             WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Returns enabled banners for `slot_key` that the viewer is NOT exempt from seeing.
    pub async fn list_visible_for_slot(
        pool: &PgPool,
        slot_key: &str,
        viewer_group_ids: &[i64],
    ) -> Result<Vec<SponsorBannerRecord>, DbError> {
        let rows = sqlx::query_as::<_, SponsorBannerRecord>(
            "SELECT id, title, slot_key, body_text, cta_label, target_url,
                    image_blob_key, image_mime, alt_text, exempt_group_ids,
                    enabled, track_counters, impression_count, click_count,
                    sort_order, created_at, updated_at
             FROM plg_sponsors_banners
             WHERE slot_key = $1 AND enabled = TRUE
             ORDER BY sort_order ASC, id ASC
             LIMIT 10",
        )
        .bind(slot_key)
        .fetch_all(pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter(|b| !is_viewer_exempt(b, viewer_group_ids))
            .collect())
    }

    pub async fn create_banner(
        pool: &PgPool,
        input: NewSponsorBannerInput<'_>,
    ) -> Result<SponsorBannerRecord, DbError> {
        let row = sqlx::query_as::<_, SponsorBannerRecord>(
            "INSERT INTO plg_sponsors_banners (
                title, slot_key, body_text, cta_label, target_url,
                image_blob_key, image_mime, alt_text, exempt_group_ids,
                track_counters, sort_order
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             RETURNING id, title, slot_key, body_text, cta_label, target_url,
                       image_blob_key, image_mime, alt_text, exempt_group_ids,
                       enabled, track_counters, impression_count, click_count,
                       sort_order, created_at, updated_at",
        )
        .bind(input.title.trim())
        .bind(input.slot_key)
        .bind(input.body_text.trim())
        .bind(input.cta_label.trim())
        .bind(input.target_url.trim())
        .bind(input.image_blob_key)
        .bind(input.image_mime)
        .bind(input.alt_text.trim())
        .bind(input.exempt_group_ids)
        .bind(input.track_counters)
        .bind(input.sort_order)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    pub async fn toggle_banner(pool: &PgPool, id: i64) -> Result<bool, DbError> {
        let next: Option<bool> = sqlx::query_scalar(
            "UPDATE plg_sponsors_banners
             SET enabled = NOT enabled, updated_at = NOW()
             WHERE id = $1
             RETURNING enabled",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(next.unwrap_or(false))
    }

    pub async fn delete_banner(pool: &PgPool, id: i64) -> Result<Option<String>, DbError> {
        let blob_key: Option<Option<String>> = sqlx::query_scalar(
            "DELETE FROM plg_sponsors_banners WHERE id = $1 RETURNING image_blob_key",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(blob_key.flatten())
    }

    pub async fn record_impressions(pool: &PgPool, banner_ids: &[i64]) -> Result<(), DbError> {
        if banner_ids.is_empty() {
            return Ok(());
        }
        sqlx::query(
            "UPDATE plg_sponsors_banners
             SET impression_count = impression_count + 1
             WHERE id = ANY($1) AND track_counters = TRUE",
        )
        .bind(banner_ids)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn record_click(pool: &PgPool, banner_id: i64) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE plg_sponsors_banners
             SET click_count = click_count + 1
             WHERE id = $1 AND track_counters = TRUE",
        )
        .bind(banner_id)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn reset_counters(pool: &PgPool, banner_id: i64) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE plg_sponsors_banners
             SET impression_count = 0, click_count = 0, updated_at = NOW()
             WHERE id = $1",
        )
        .bind(banner_id)
        .execute(pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_safe_urls_and_rejects_javascript_schemes() {
        assert_eq!(
            validate_sponsor_target_url("https://sponsor.example.org/promo"),
            Some("https://sponsor.example.org/promo".to_string())
        );
        assert_eq!(
            validate_sponsor_target_url("/pages/support-us"),
            Some("/pages/support-us".to_string())
        );
        assert_eq!(validate_sponsor_target_url("javascript:alert(1)"), None);
        assert_eq!(validate_sponsor_target_url("data:text/html,hi"), None);
        assert_eq!(validate_sponsor_target_url("//evil.example/x"), None);
    }

    #[test]
    fn group_exemption_hides_banner_for_supporters_and_staff() {
        let banner = SponsorBannerRecord {
            id: 7,
            title: "Community Host".to_string(),
            slot_key: "header".to_string(),
            body_text: "Self-hosted hardware".to_string(),
            cta_label: "Visit".to_string(),
            target_url: "https://sponsor.example.org".to_string(),
            image_blob_key: None,
            image_mime: None,
            alt_text: String::new(),
            exempt_group_ids: vec![1, 2, 5],
            enabled: true,
            track_counters: true,
            impression_count: 0,
            click_count: 0,
            sort_order: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        assert!(is_viewer_exempt(&banner, &[1])); // Admin exempt
        assert!(is_viewer_exempt(&banner, &[3, 5])); // Secondary group Supporter exempt
        assert!(!is_viewer_exempt(&banner, &[3])); // Regular member sees banner
        assert!(!is_viewer_exempt(&banner, &[])); // Guest sees banner
    }

    #[test]
    fn rendered_banner_html_is_escaped_and_zero_script() {
        let banner = SponsorBannerRecord {
            id: 9,
            title: "<script>alert(1)</script>Partner".to_string(),
            slot_key: "footer".to_string(),
            body_text: "Local sponsor".to_string(),
            cta_label: "Go".to_string(),
            target_url: "https://partner.example.com".to_string(),
            image_blob_key: None,
            image_mime: None,
            alt_text: String::new(),
            exempt_group_ids: vec![],
            enabled: true,
            track_counters: true,
            impression_count: 0,
            click_count: 0,
            sort_order: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let html = render_banner_html(&banner, "");
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;Partner"));
        assert!(html.contains("/plugins/sponsors/go/9"));
    }
}
