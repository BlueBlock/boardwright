//! First-party `bw-embeds` plugin: SSRF-safe OpenGraph fetcher, YouTube click-to-load cards, and PostgreSQL cache.

use std::net::SocketAddr;
use std::time::Duration;

use async_trait::async_trait;
use bw_bbcode::sanitize::sanitize_html;
use bw_core::plugin::{BoardwrightPlugin, PluginMetadata, PluginMigration};
use bw_core::ssrf::is_publicly_routable_ip;
use bw_db::error::DbError;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use sqlx::{FromRow, PgPool};
use thiserror::Error;
use url::Url;

const MAX_FETCH_BYTES: usize = 512 * 1024;
const MAX_REDIRECT_HOPS: usize = 3;

#[derive(Debug, Error)]
pub enum EmbedError {
    #[error("invalid or disallowed URL: {0}")]
    InvalidUrl(String),
    #[error("blocked non-public destination IP")]
    SsrfBlocked,
    #[error("too many redirects")]
    TooManyRedirects,
    #[error("http fetch failed: {0}")]
    Fetch(String),
    #[error("response exceeded {MAX_FETCH_BYTES} bytes")]
    ResponseTooLarge,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EmbedCardData {
    pub canonical_url: String,
    pub provider: String,
    pub title: String,
    pub description: String,
    pub status: String,
}

#[derive(Debug, Clone, FromRow)]
struct EmbedCacheRow {
    canonical_url: String,
    provider: String,
    title: String,
    description: String,
    status: String,
    expires_at: DateTime<Utc>,
}

pub struct EmbedsPlugin {
    pub pool: PgPool,
}

impl EmbedsPlugin {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl BoardwrightPlugin for EmbedsPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            id: "embeds",
            name: "Rich Media & Link Cards",
            version: "1.0.0",
            description: "SSRF-safe OpenGraph link cards and privacy-enhanced YouTube click-to-load embeds.",
            default_enabled: true,
        }
    }

    fn migrations(&self) -> Vec<PluginMigration> {
        vec![PluginMigration {
            version: 1,
            sql: "CREATE TABLE IF NOT EXISTS plg_embeds_cache (
                url_hash      BYTEA PRIMARY KEY,
                canonical_url TEXT NOT NULL,
                provider      TEXT NOT NULL,
                title         TEXT NOT NULL DEFAULT '',
                description   TEXT NOT NULL DEFAULT '',
                author_name   TEXT NOT NULL DEFAULT '',
                thumbnail_key TEXT,
                card_json     JSONB NOT NULL DEFAULT '{}'::jsonb,
                status        TEXT NOT NULL CHECK (status IN ('ok', 'failed', 'blocked')),
                fetched_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                expires_at    TIMESTAMPTZ NOT NULL
            )",
        }]
    }
}

/// Validates URL scheme/credentials, resolves DNS, enforces globally routable IPs,
/// connects directly to the pinned IP, and follows up to 3 SSRF-validated redirects.
pub async fn validate_and_fetch_safe_url(raw_url: &str) -> Result<(String, String), EmbedError> {
    let mut current = Url::parse(raw_url).map_err(|e| EmbedError::InvalidUrl(e.to_string()))?;

    for _hop in 0..=MAX_REDIRECT_HOPS {
        if current.scheme() != "https" {
            return Err(EmbedError::InvalidUrl(
                "Only https:// URLs are permitted.".to_string(),
            ));
        }
        if !current.username().is_empty() || current.password().is_some() {
            return Err(EmbedError::InvalidUrl(
                "Embedded credentials are not permitted.".to_string(),
            ));
        }
        let host = current
            .host_str()
            .ok_or_else(|| EmbedError::InvalidUrl("URL host missing.".to_string()))?
            .to_string();
        let port = current.port_or_known_default().unwrap_or(443);

        // If host is an IP literal, validate immediately without relying solely on DNS.
        if let Ok(ip) = host
            .trim_matches(|c| c == '[' || c == ']')
            .parse::<std::net::IpAddr>()
            && !is_publicly_routable_ip(ip)
        {
            return Err(EmbedError::SsrfBlocked);
        }

        let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|e| EmbedError::Fetch(e.to_string()))?
            .collect();
        if resolved.is_empty() {
            return Err(EmbedError::Fetch(
                "DNS resolution returned no addresses".to_string(),
            ));
        }
        for addr in &resolved {
            if !is_publicly_routable_ip(addr.ip()) {
                return Err(EmbedError::SsrfBlocked);
            }
        }

        let pinned_addr = resolved[0];
        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .resolve(&host, pinned_addr)
            .user_agent("Boardwright-Embeds/1.0")
            .build()
            .map_err(|e| EmbedError::Fetch(e.to_string()))?;

        let mut resp = client
            .get(current.as_str())
            .send()
            .await
            .map_err(|e| EmbedError::Fetch(e.to_string()))?;

        if resp.status().is_redirection() {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| EmbedError::Fetch("Redirect missing Location".to_string()))?;
            current = current
                .join(loc)
                .map_err(|e| EmbedError::InvalidUrl(e.to_string()))?;
            continue;
        }

        if !resp.status().is_success() {
            return Err(EmbedError::Fetch(format!("HTTP {}", resp.status())));
        }

        let mut buf = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| EmbedError::Fetch(e.to_string()))?
        {
            if buf.len().saturating_add(chunk.len()) > MAX_FETCH_BYTES {
                return Err(EmbedError::ResponseTooLarge);
            }
            buf.extend_from_slice(&chunk);
        }
        let body = String::from_utf8_lossy(&buf).into_owned();
        return Ok((current.to_string(), body));
    }

    Err(EmbedError::TooManyRedirects)
}

#[must_use]
pub fn extract_youtube_id(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let id = if host == "youtu.be" {
        parsed.path_segments()?.next().map(ToOwned::to_owned)
    } else if host == "youtube.com"
        || host == "www.youtube.com"
        || host == "m.youtube.com"
        || host == "www.youtube-nocookie.com"
    {
        if parsed.path() == "/watch" {
            parsed
                .query_pairs()
                .find(|(k, _)| k == "v")
                .map(|(_, v)| v.into_owned())
        } else {
            let mut segs = parsed.path_segments()?;
            let first = segs.next()?;
            if matches!(first, "embed" | "shorts" | "live") {
                segs.next().map(ToOwned::to_owned)
            } else {
                None
            }
        }
    } else {
        None
    }?;

    let clean: String = id
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if (6..=32).contains(&clean.len()) {
        Some(clean)
    } else {
        None
    }
}

#[must_use]
pub fn parse_opengraph_metadata(html: &str) -> (String, String, String) {
    let mut title = String::new();
    let mut description = String::new();
    let mut site_name = String::new();

    for meta_slice in html.split("<meta ").skip(1).take(64) {
        let Some((attrs, _)) = meta_slice.split_once('>') else {
            continue;
        };
        let lower = attrs.to_ascii_lowercase();
        if let Some(content) = extract_attr(attrs, "content") {
            if lower.contains("property=\"og:title\"") || lower.contains("name=\"og:title\"") {
                title = content;
            } else if lower.contains("property=\"og:description\"")
                || lower.contains("name=\"description\"")
            {
                if description.is_empty() {
                    description = content;
                }
            } else if lower.contains("property=\"og:site_name\"") {
                site_name = content;
            }
        }
    }
    if title.is_empty()
        && let Some((_, rest)) = html.split_once("<title>")
        && let Some((t, _)) = rest.split_once("</title>")
    {
        title = t.trim().to_string();
    }

    (
        title.chars().take(180).collect(),
        description.chars().take(280).collect(),
        site_name.chars().take(80).collect(),
    )
}

fn extract_attr(attrs: &str, name: &str) -> Option<String> {
    let key = format!("{name}=\"");
    if let Some((_, rest)) = attrs.split_once(&key)
        && let Some((val, _)) = rest.split_once('"')
    {
        return Some(val.trim().to_string());
    }
    let key_sq = format!("{name}='");
    if let Some((_, rest)) = attrs.split_once(&key_sq)
        && let Some((val, _)) = rest.split_once('\'')
    {
        return Some(val.trim().to_string());
    }
    None
}

fn html_esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub struct EmbedsRepo;

impl EmbedsRepo {
    pub async fn get_or_resolve(
        pool: &PgPool,
        raw_url: &str,
        fetch_metadata: bool,
    ) -> Result<Option<EmbedCardData>, DbError> {
        if let Some(yt_id) = extract_youtube_id(raw_url) {
            return Ok(Some(EmbedCardData {
                canonical_url: format!("https://www.youtube-nocookie.com/embed/{yt_id}"),
                provider: "youtube".to_string(),
                title: "YouTube Video (Privacy-Enhanced Click to Load)".to_string(),
                description: format!("Video ID: {yt_id}"),
                status: "ok".to_string(),
            }));
        }

        if !fetch_metadata {
            return Ok(None);
        }

        let mut hasher = Sha256::new();
        hasher.update(raw_url.as_bytes());
        let hash = hasher.finalize().to_vec();

        let cached: Option<EmbedCacheRow> = sqlx::query_as(
            "SELECT canonical_url, provider, title, description, status, expires_at
             FROM plg_embeds_cache
             WHERE url_hash = $1",
        )
        .bind(&hash)
        .fetch_optional(pool)
        .await?;

        if let Some(row) = cached
            && row.expires_at > Utc::now()
        {
            if row.status == "ok" {
                return Ok(Some(EmbedCardData {
                    canonical_url: row.canonical_url,
                    provider: row.provider,
                    title: row.title,
                    description: row.description,
                    status: row.status,
                }));
            }
            return Ok(None);
        }

        let (status, canonical, provider, title, description, ttl_mins) =
            match validate_and_fetch_safe_url(raw_url).await {
                Ok((final_url, body)) => {
                    let (t, d, site) = parse_opengraph_metadata(&body);
                    let prov = if site.is_empty() {
                        Url::parse(&final_url)
                            .ok()
                            .and_then(|u| u.host_str().map(ToOwned::to_owned))
                            .unwrap_or_else(|| "link".to_string())
                    } else {
                        site
                    };
                    let final_title = if t.is_empty() { final_url.clone() } else { t };
                    ("ok", final_url, prov, final_title, d, 24 * 60)
                }
                Err(EmbedError::SsrfBlocked | EmbedError::InvalidUrl(_)) => (
                    "blocked",
                    raw_url.to_string(),
                    "blocked".to_string(),
                    String::new(),
                    String::new(),
                    24 * 60,
                ),
                Err(_) => (
                    "failed",
                    raw_url.to_string(),
                    "failed".to_string(),
                    String::new(),
                    String::new(),
                    15,
                ),
            };

        let expires_at = Utc::now() + ChronoDuration::minutes(ttl_mins);
        sqlx::query(
            "INSERT INTO plg_embeds_cache (
                url_hash, canonical_url, provider, title, description, card_json, status, fetched_at, expires_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, NOW(), $8)
             ON CONFLICT (url_hash) DO UPDATE
             SET canonical_url = EXCLUDED.canonical_url,
                 provider = EXCLUDED.provider,
                 title = EXCLUDED.title,
                 description = EXCLUDED.description,
                 card_json = EXCLUDED.card_json,
                 status = EXCLUDED.status,
                 fetched_at = NOW(),
                 expires_at = EXCLUDED.expires_at",
        )
        .bind(&hash)
        .bind(&canonical)
        .bind(&provider)
        .bind(&title)
        .bind(&description)
        .bind(Value::Object(Default::default()))
        .bind(status)
        .bind(expires_at)
        .execute(pool)
        .await?;

        if status == "ok" {
            Ok(Some(EmbedCardData {
                canonical_url: canonical,
                provider,
                title,
                description,
                status: status.to_string(),
            }))
        } else {
            Ok(None)
        }
    }
}

/// Scans rendered HTML for standalone-line `<p><a href="https://...">...</a></p>` blocks
/// and appends `ammonia`-sanitized `.bw-embed-card` rich cards cleanly.
pub async fn transform_rendered_html(pool: &PgPool, html: &str, fetch_metadata: bool) -> String {
    let mut cards_to_append: Vec<(String, String)> = Vec::new();
    for seg in html.split("<p>").skip(1) {
        let Some((inner, _)) = seg.split_once("</p>") else {
            continue;
        };
        let trimmed = inner.trim();
        let href = if trimmed.starts_with("<a ")
            && trimmed.ends_with("</a>")
            && trimmed.matches("<a ").count() == 1
        {
            extract_attr(trimmed, "href")
        } else if trimmed.starts_with("https://")
            && !trimmed.contains('<')
            && !trimmed.contains(char::is_whitespace)
        {
            Some(trimmed.to_string())
        } else {
            None
        };
        let Some(href) = href else {
            continue;
        };
        if !href.starts_with("https://") {
            continue;
        }
        if let Ok(Some(card)) = EmbedsRepo::get_or_resolve(pool, &href, fetch_metadata).await {
            let card_html = format!(
                "<div class=\"bw-embed-card\" data-bw-embed=\"{}\"><p><strong>{}</strong></p>{}<p><a href=\"{}\" target=\"_blank\">{}</a></p></div>",
                html_esc(&card.provider),
                html_esc(&card.title),
                if card.description.is_empty() {
                    String::new()
                } else {
                    format!("<p>{}</p>", html_esc(&card.description))
                },
                html_esc(&card.canonical_url),
                if card.provider == "youtube" {
                    "Watch on YouTube (no-cookie)".to_string()
                } else {
                    html_esc(&card.provider)
                },
            );
            cards_to_append.push((format!("<p>{inner}</p>"), card_html));
        }
    }

    if cards_to_append.is_empty() {
        return html.to_string();
    }

    let mut result = html.to_string();
    for (needle, card_html) in cards_to_append {
        if !result.contains(&card_html) {
            let replacement = format!("{needle}{card_html}");
            result = result.replacen(&needle, &replacement, 1);
        }
    }
    sanitize_html(&result)
}
