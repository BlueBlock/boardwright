//! First-party `bw-embeds` plugin: SSRF-safe OpenGraph fetcher, privacy-enhanced YouTube/Vimeo
//! click-to-load cards, theme-native X/Twitter fallback cards, PostgreSQL cache, and historical
//! post embed backfill.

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
const MAX_EMBEDS_PER_POST: usize = 5;
const DEFAULT_X_FALLBACK_BASE: &str = "https://api.fxtwitter.com";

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

#[derive(Debug, Clone, Default)]
pub struct EmbedOptions {
    pub fetch_metadata: bool,
    pub x_fallback_enabled: bool,
    pub x_fallback_base_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EmbedCardData {
    pub canonical_url: String,
    pub provider: String,
    pub title: String,
    pub description: String,
    pub status: String,
    #[serde(default)]
    pub author_name: String,
    #[serde(default)]
    pub author_handle: String,
    #[serde(default)]
    pub created_label: String,
    #[serde(default)]
    pub quote_text: String,
    #[serde(default)]
    pub video_id: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct BackfillEmbedsSummary {
    pub posts_scanned: u64,
    pub posts_updated: u64,
}

#[derive(Debug, Clone, FromRow)]
struct EmbedCacheRow {
    canonical_url: String,
    provider: String,
    title: String,
    description: String,
    author_name: String,
    card_json: Value,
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
            version: "2.0.0",
            description: "SSRF-safe OpenGraph cards, theme-native X/Twitter fallback cards, and privacy-enhanced YouTube/Vimeo click-to-load embeds.",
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
            .timeout(Duration::from_secs(4))
            .resolve(&host, pinned_addr)
            .user_agent("Boardwright-Embeds/2.0")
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
pub fn extract_vimeo_id(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let mut segs = parsed.path_segments()?;
    let candidate = if host == "vimeo.com" || host == "www.vimeo.com" {
        let first = segs.next()?;
        if first == "video" {
            segs.next()?
        } else {
            first
        }
    } else if host == "player.vimeo.com" {
        if segs.next()? != "video" {
            return None;
        }
        segs.next()?
    } else {
        return None;
    };

    if (4..=16).contains(&candidate.len()) && candidate.bytes().all(|b| b.is_ascii_digit()) {
        Some(candidate.to_string())
    } else {
        None
    }
}

/// Extracts `(handle, status_id)` from `x.com` / `twitter.com` status URLs.
#[must_use]
pub fn extract_x_status(raw_url: &str) -> Option<(String, String)> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !matches!(
        host.as_str(),
        "x.com"
            | "www.x.com"
            | "mobile.x.com"
            | "twitter.com"
            | "www.twitter.com"
            | "mobile.twitter.com"
            | "fxtwitter.com"
            | "vxtwitter.com"
            | "fixupx.com"
    ) {
        return None;
    }

    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() < 3 {
        return None;
    }
    let handle = segs[0];
    let kind = segs[1];
    let status_id = segs[2];

    if !matches!(kind, "status" | "statuses") {
        return None;
    }
    let valid_handle = (1..=32).contains(&handle.len())
        && handle
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    let valid_id =
        (5..=30).contains(&status_id.len()) && status_id.bytes().all(|b| b.is_ascii_digit());
    if valid_handle && valid_id {
        Some((handle.to_string(), status_id.to_string()))
    } else {
        None
    }
}

/// Parses an FxTwitter-compatible JSON status payload into an `EmbedCardData`.
#[must_use]
pub fn parse_x_fallback_json(
    handle: &str,
    status_id: &str,
    raw_json: &str,
) -> Option<EmbedCardData> {
    let parsed: Value = serde_json::from_str(raw_json).ok()?;
    let tweet = parsed.get("tweet")?;

    let text = tweet
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let author_name = tweet
        .pointer("/author/name")
        .and_then(Value::as_str)
        .unwrap_or(handle)
        .trim();
    let author_handle = tweet
        .pointer("/author/screen_name")
        .and_then(Value::as_str)
        .unwrap_or(handle)
        .trim();
    let created_label = tweet
        .get("created_at")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    let quote_text = tweet
        .get("quote")
        .and_then(|q| {
            let q_author = q
                .pointer("/author/screen_name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let q_body = q.get("text").and_then(Value::as_str).unwrap_or("").trim();
            if q_body.is_empty() {
                None
            } else if q_author.is_empty() {
                Some(q_body.chars().take(280).collect::<String>())
            } else {
                Some(format!(
                    "@{q_author}: {}",
                    q_body.chars().take(240).collect::<String>()
                ))
            }
        })
        .unwrap_or_default();

    let canonical_url = format!("https://x.com/{author_handle}/status/{status_id}");
    Some(EmbedCardData {
        canonical_url,
        provider: "x".to_string(),
        title: format!("{author_name} (@{author_handle})"),
        description: text.chars().take(600).collect(),
        status: "ok".to_string(),
        author_name: author_name.chars().take(80).collect(),
        author_handle: author_handle.chars().take(40).collect(),
        created_label: created_label.chars().take(64).collect(),
        quote_text,
        video_id: String::new(),
    })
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
        Self::get_or_resolve_with_options(
            pool,
            raw_url,
            &EmbedOptions {
                fetch_metadata,
                x_fallback_enabled: fetch_metadata,
                x_fallback_base_url: None,
            },
        )
        .await
    }

    pub async fn get_or_resolve_with_options(
        pool: &PgPool,
        raw_url: &str,
        opts: &EmbedOptions,
    ) -> Result<Option<EmbedCardData>, DbError> {
        if let Some(yt_id) = extract_youtube_id(raw_url) {
            return Ok(Some(EmbedCardData {
                canonical_url: format!("https://www.youtube-nocookie.com/embed/{yt_id}"),
                provider: "youtube".to_string(),
                title: "YouTube Video (Privacy-Enhanced Click to Load)".to_string(),
                description: format!("Video ID: {yt_id}"),
                status: "ok".to_string(),
                author_name: "YouTube".to_string(),
                author_handle: String::new(),
                created_label: String::new(),
                quote_text: String::new(),
                video_id: yt_id,
            }));
        }

        if let Some(vimeo_id) = extract_vimeo_id(raw_url) {
            return Ok(Some(EmbedCardData {
                canonical_url: format!("https://vimeo.com/{vimeo_id}"),
                provider: "vimeo".to_string(),
                title: "Vimeo Video (Click to Load)".to_string(),
                description: format!("Video ID: {vimeo_id}"),
                status: "ok".to_string(),
                author_name: "Vimeo".to_string(),
                author_handle: String::new(),
                created_label: String::new(),
                quote_text: String::new(),
                video_id: vimeo_id,
            }));
        }

        if let Some((handle, status_id)) = extract_x_status(raw_url) {
            return Self::resolve_x_status(pool, &handle, &status_id, opts).await;
        }

        if !opts.fetch_metadata {
            return Ok(None);
        }

        let mut hasher = Sha256::new();
        hasher.update(raw_url.as_bytes());
        let hash = hasher.finalize().to_vec();

        if let Some(row) = Self::load_cached(pool, &hash).await? {
            if row.status == "ok" {
                return Ok(Some(card_from_cache_row(row)));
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

        Self::store_cache(
            pool,
            &hash,
            &canonical,
            &provider,
            &title,
            &description,
            "",
            Value::Object(Default::default()),
            status,
            ttl_mins,
        )
        .await?;

        if status == "ok" {
            Ok(Some(EmbedCardData {
                canonical_url: canonical,
                provider,
                title,
                description,
                status: status.to_string(),
                author_name: String::new(),
                author_handle: String::new(),
                created_label: String::new(),
                quote_text: String::new(),
                video_id: String::new(),
            }))
        } else {
            Ok(None)
        }
    }

    async fn resolve_x_status(
        pool: &PgPool,
        handle: &str,
        status_id: &str,
        opts: &EmbedOptions,
    ) -> Result<Option<EmbedCardData>, DbError> {
        let canonical = format!("https://x.com/{handle}/status/{status_id}");
        let fallback_card = EmbedCardData {
            canonical_url: canonical.clone(),
            provider: "x".to_string(),
            title: format!("@{handle} on X"),
            description: String::new(),
            status: "ok".to_string(),
            author_name: handle.to_string(),
            author_handle: handle.to_string(),
            created_label: String::new(),
            quote_text: String::new(),
            video_id: String::new(),
        };

        if !opts.x_fallback_enabled && !opts.fetch_metadata {
            return Ok(Some(fallback_card));
        }

        let mut hasher = Sha256::new();
        hasher.update(canonical.as_bytes());
        let hash = hasher.finalize().to_vec();

        if let Some(row) = Self::load_cached(pool, &hash).await? {
            if row.status == "ok" {
                return Ok(Some(card_from_cache_row(row)));
            }
            return Ok(Some(fallback_card));
        }

        let base = opts
            .x_fallback_base_url
            .as_deref()
            .unwrap_or(DEFAULT_X_FALLBACK_BASE)
            .trim_end_matches('/');
        let api_url = format!("{base}/{handle}/status/{status_id}");

        match validate_and_fetch_safe_url(&api_url).await {
            Ok((_, body)) => {
                if let Some(card) = parse_x_fallback_json(handle, status_id, &body) {
                    let card_json = serde_json::json!({
                        "author_handle": card.author_handle,
                        "created_label": card.created_label,
                        "quote_text": card.quote_text,
                    });
                    Self::store_cache(
                        pool,
                        &hash,
                        &card.canonical_url,
                        "x",
                        &card.title,
                        &card.description,
                        &card.author_name,
                        card_json,
                        "ok",
                        24 * 60,
                    )
                    .await?;
                    return Ok(Some(card));
                }
                Self::store_cache(
                    pool,
                    &hash,
                    &canonical,
                    "x",
                    &fallback_card.title,
                    "",
                    handle,
                    Value::Object(Default::default()),
                    "failed",
                    15,
                )
                .await?;
                Ok(Some(fallback_card))
            }
            Err(_) => {
                Self::store_cache(
                    pool,
                    &hash,
                    &canonical,
                    "x",
                    &fallback_card.title,
                    "",
                    handle,
                    Value::Object(Default::default()),
                    "failed",
                    15,
                )
                .await?;
                Ok(Some(fallback_card))
            }
        }
    }

    async fn load_cached(pool: &PgPool, hash: &[u8]) -> Result<Option<EmbedCacheRow>, DbError> {
        let cached: Option<EmbedCacheRow> = sqlx::query_as(
            "SELECT canonical_url, provider, title, description, author_name, card_json, status, expires_at
             FROM plg_embeds_cache
             WHERE url_hash = $1",
        )
        .bind(hash)
        .fetch_optional(pool)
        .await?;
        Ok(cached.filter(|row| row.expires_at > Utc::now()))
    }

    #[allow(clippy::too_many_arguments)]
    async fn store_cache(
        pool: &PgPool,
        hash: &[u8],
        canonical: &str,
        provider: &str,
        title: &str,
        description: &str,
        author_name: &str,
        card_json: Value,
        status: &str,
        ttl_mins: i64,
    ) -> Result<(), DbError> {
        let expires_at = Utc::now() + ChronoDuration::minutes(ttl_mins);
        sqlx::query(
            "INSERT INTO plg_embeds_cache (
                url_hash, canonical_url, provider, title, description, author_name, card_json, status, fetched_at, expires_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NOW(), $9)
             ON CONFLICT (url_hash) DO UPDATE
             SET canonical_url = EXCLUDED.canonical_url,
                 provider = EXCLUDED.provider,
                 title = EXCLUDED.title,
                 description = EXCLUDED.description,
                 author_name = EXCLUDED.author_name,
                 card_json = EXCLUDED.card_json,
                 status = EXCLUDED.status,
                 fetched_at = NOW(),
                 expires_at = EXCLUDED.expires_at",
        )
        .bind(hash)
        .bind(canonical)
        .bind(provider)
        .bind(title)
        .bind(description)
        .bind(author_name)
        .bind(card_json)
        .bind(status)
        .bind(expires_at)
        .execute(pool)
        .await?;
        Ok(())
    }
}

fn card_from_cache_row(row: EmbedCacheRow) -> EmbedCardData {
    let author_handle = row
        .card_json
        .get("author_handle")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let created_label = row
        .card_json
        .get("created_label")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let quote_text = row
        .card_json
        .get("quote_text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    EmbedCardData {
        canonical_url: row.canonical_url,
        provider: row.provider,
        title: row.title,
        description: row.description,
        status: row.status,
        author_name: row.author_name,
        author_handle,
        created_label,
        quote_text,
        video_id: String::new(),
    }
}

#[must_use]
pub fn render_embed_card_html(card: &EmbedCardData) -> String {
    match card.provider.as_str() {
        "youtube" if !card.video_id.is_empty() => format!(
            "<div class=\"bw-embed-card bw-embed-yt\" data-bw-embed=\"youtube\" data-bw-yt-id=\"{}\">\
             <div class=\"bw-embed-header\"><span class=\"bw-embed-badge\">YouTube</span><span class=\"bw-embed-author\">{}</span></div>\
             <div class=\"bw-embed-play\">&#9654; Click to load privacy-enhanced YouTube player</div>\
             <div class=\"bw-embed-footer\"><a class=\"bw-embed-link\" href=\"{}\" target=\"_blank\">Watch on YouTube</a></div>\
             </div>",
            html_esc(&card.video_id),
            html_esc(&card.title),
            html_esc(&card.canonical_url),
        ),
        "vimeo" if !card.video_id.is_empty() => format!(
            "<div class=\"bw-embed-card bw-embed-vimeo\" data-bw-embed=\"vimeo\" data-bw-vimeo-id=\"{}\">\
             <div class=\"bw-embed-header\"><span class=\"bw-embed-badge\">Vimeo</span><span class=\"bw-embed-author\">{}</span></div>\
             <div class=\"bw-embed-play\">&#9654; Click to load Vimeo player</div>\
             <div class=\"bw-embed-footer\"><a class=\"bw-embed-link\" href=\"{}\" target=\"_blank\">Watch on Vimeo</a></div>\
             </div>",
            html_esc(&card.video_id),
            html_esc(&card.title),
            html_esc(&card.canonical_url),
        ),
        "x" => {
            let author = if card.author_name.is_empty() {
                html_esc(&card.title)
            } else {
                html_esc(&card.author_name)
            };
            let handle_span = if card.author_handle.is_empty() {
                String::new()
            } else {
                format!(
                    "<span class=\"bw-embed-handle\">@{}</span>",
                    html_esc(&card.author_handle)
                )
            };
            let time_span = if card.created_label.is_empty() {
                String::new()
            } else {
                format!(
                    "<span class=\"bw-embed-time\">{}</span>",
                    html_esc(&card.created_label)
                )
            };
            let body_div = if card.description.is_empty() {
                String::new()
            } else {
                format!(
                    "<div class=\"bw-embed-body\"><p>{}</p></div>",
                    html_esc(&card.description)
                )
            };
            let quote_div = if card.quote_text.is_empty() {
                String::new()
            } else {
                format!(
                    "<div class=\"bw-embed-quote\"><p>{}</p></div>",
                    html_esc(&card.quote_text)
                )
            };
            format!(
                "<div class=\"bw-embed-card bw-embed-x\" data-bw-embed=\"x\">\
                 <div class=\"bw-embed-header\"><span class=\"bw-embed-badge\">X</span><span class=\"bw-embed-author\">{author}</span>{handle_span}{time_span}</div>\
                 {body_div}{quote_div}\
                 <div class=\"bw-embed-footer\"><a class=\"bw-embed-link\" href=\"{}\" target=\"_blank\">View post on X</a></div>\
                 </div>",
                html_esc(&card.canonical_url),
            )
        }
        _ => {
            let desc_div = if card.description.is_empty() {
                String::new()
            } else {
                format!(
                    "<div class=\"bw-embed-body\"><p>{}</p></div>",
                    html_esc(&card.description)
                )
            };
            format!(
                "<div class=\"bw-embed-card\" data-bw-embed=\"{}\">\
                 <div class=\"bw-embed-header\"><span class=\"bw-embed-badge\">{}</span><span class=\"bw-embed-author\">{}</span></div>\
                 {desc_div}\
                 <div class=\"bw-embed-footer\"><a class=\"bw-embed-link\" href=\"{}\" target=\"_blank\">{}</a></div>\
                 </div>",
                html_esc(&card.provider),
                html_esc(&card.provider),
                html_esc(&card.title),
                html_esc(&card.canonical_url),
                html_esc(&card.canonical_url),
            )
        }
    }
}

/// Scans rendered HTML for standalone-line URLs (`<p><a href="https://...">...</a></p>` or
/// standalone `<br>`-separated URL lines inside `<p>...</p>`) and appends `ammonia`-sanitized
/// `.bw-embed-card` rich cards cleanly.
pub async fn transform_rendered_html(pool: &PgPool, html: &str, fetch_metadata: bool) -> String {
    transform_rendered_html_with_options(
        pool,
        html,
        &EmbedOptions {
            fetch_metadata,
            x_fallback_enabled: fetch_metadata,
            x_fallback_base_url: None,
        },
    )
    .await
}

pub async fn transform_rendered_html_with_options(
    pool: &PgPool,
    html: &str,
    opts: &EmbedOptions,
) -> String {
    let mut cards_to_append: Vec<(String, String)> = Vec::new();
    let mut seen_urls: Vec<String> = Vec::new();

    for seg in html.split("<p>").skip(1) {
        if cards_to_append.len() >= MAX_EMBEDS_PER_POST {
            break;
        }
        let Some((inner, _)) = seg.split_once("</p>") else {
            continue;
        };

        let normalized_lines = inner.replace("<br />", "<br>").replace("<br/>", "<br>");
        let mut matched_paragraph_cards = Vec::new();
        for line in normalized_lines.split("<br>") {
            if cards_to_append.len() + matched_paragraph_cards.len() >= MAX_EMBEDS_PER_POST {
                break;
            }
            let Some(href) = extract_standalone_https_url(line.trim()) else {
                continue;
            };
            if seen_urls.contains(&href) {
                continue;
            }
            if let Ok(Some(card)) = EmbedsRepo::get_or_resolve_with_options(pool, &href, opts).await
            {
                seen_urls.push(href);
                matched_paragraph_cards.push(render_embed_card_html(&card));
            }
        }

        if !matched_paragraph_cards.is_empty() {
            cards_to_append.push((format!("<p>{inner}</p>"), matched_paragraph_cards.join("")));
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

fn extract_standalone_https_url(trimmed: &str) -> Option<String> {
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
    }?;

    if href.starts_with("https://") {
        Some(href)
    } else {
        None
    }
}

/// Scans approved non-deleted posts containing `https://` links that do not yet carry
/// `data-bw-embed=` and enriches `posts.body_html_cache` idempotently.
pub async fn backfill_post_embeds(
    pool: &PgPool,
    opts: &EmbedOptions,
    limit: i64,
) -> Result<BackfillEmbedsSummary, DbError> {
    let batch_limit = limit.clamp(1, 5000);
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT id, body_html_cache
         FROM posts
         WHERE deleted_at IS NULL
           AND is_approved = TRUE
           AND body_html_cache LIKE '%https://%'
           AND body_html_cache NOT LIKE '%data-bw-embed=%'
         ORDER BY id DESC
         LIMIT $1",
    )
    .bind(batch_limit)
    .fetch_all(pool)
    .await?;

    let mut summary = BackfillEmbedsSummary {
        posts_scanned: rows.len() as u64,
        posts_updated: 0,
    };

    for (post_id, html_cache) in rows {
        let updated = transform_rendered_html_with_options(pool, &html_cache, opts).await;
        if updated != html_cache {
            sqlx::query("UPDATE posts SET body_html_cache = $2 WHERE id = $1")
                .bind(post_id)
                .bind(&updated)
                .execute(pool)
                .await?;
            summary.posts_updated += 1;
        }
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_youtube_vimeo_and_x_urls() {
        assert_eq!(
            extract_youtube_id("https://youtu.be/dQw4w9WgXcQ?t=42"),
            Some("dQw4w9WgXcQ".to_string())
        );
        assert_eq!(
            extract_youtube_id("https://www.youtube.com/shorts/abcDEF12345"),
            Some("abcDEF12345".to_string())
        );
        assert_eq!(
            extract_vimeo_id("https://vimeo.com/123456789"),
            Some("123456789".to_string())
        );
        assert_eq!(
            extract_vimeo_id("https://player.vimeo.com/video/987654321"),
            Some("987654321".to_string())
        );
        assert_eq!(
            extract_x_status("https://x.com/rustlang/status/1899123456789012345?s=20"),
            Some(("rustlang".to_string(), "1899123456789012345".to_string()))
        );
        assert_eq!(
            extract_x_status("https://mobile.twitter.com/alice_dev/statuses/1234567890"),
            Some(("alice_dev".to_string(), "1234567890".to_string()))
        );
        assert_eq!(extract_x_status("https://x.com/home"), None);
    }

    #[test]
    fn parses_x_fallback_json_and_sanitizes_xss() {
        let payload = r#"{
            "code": 200,
            "tweet": {
                "text": "Hello <script>alert(1)</script> world!",
                "created_at": "Thu Dec 17 2026",
                "author": { "name": "Alice <b>Dev</b>", "screen_name": "alicedev" },
                "quote": {
                    "text": "Quoted <img src=x onerror=alert(2)> text",
                    "author": { "screen_name": "bob" }
                }
            }
        }"#;
        let card = parse_x_fallback_json("alicedev", "9876543210", payload)
            .expect("valid x fallback json");
        assert_eq!(card.provider, "x");
        assert_eq!(card.author_handle, "alicedev");
        assert!(card.quote_text.contains("@bob:"));

        let html = sanitize_html(&render_embed_card_html(&card));
        assert!(html.contains("bw-embed-x"));
        assert!(html.contains("@alicedev"));
        assert!(!html.contains("<script"));
        assert!(!html.contains("<img"));
        assert!(html.contains("&lt;script&gt;"));
    }

    #[test]
    fn sanitized_youtube_card_preserves_safe_id_and_rejects_bad_id() {
        let good = EmbedCardData {
            canonical_url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
            provider: "youtube".to_string(),
            title: "Demo Video".to_string(),
            description: String::new(),
            status: "ok".to_string(),
            author_name: "YouTube".to_string(),
            author_handle: String::new(),
            created_label: String::new(),
            quote_text: String::new(),
            video_id: "dQw4w9WgXcQ".to_string(),
        };
        let rendered = sanitize_html(&render_embed_card_html(&good));
        assert!(rendered.contains("data-bw-yt-id=\"dQw4w9WgXcQ\""));
        assert!(!rendered.contains("<iframe"));

        let hostile =
            "<div class=\"bw-embed-card bw-embed-yt\" data-bw-yt-id=\"../../evil?x=1\"></div>";
        let cleaned = sanitize_html(hostile);
        assert!(!cleaned.contains("data-bw-yt-id="));
    }
}
