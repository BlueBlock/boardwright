//! First-party `bw-embeds` plugin (v3.0.0 — Privacy-First Rich Embeds, `BP-053` & `BP-054`):
//! - Zero third-party browser requests on page load (strict two-click facades + local cached thumbnails)
//! - 3-mode global policy: `cached_thumbnails` (default), `text_only`, `offline`
//! - SSRF-pinned metadata & thumbnail fetching with EXIF stripping and `BlobStore` storage
//! - Expanded media & audio providers: YouTube (real titles + `?t=` + canonical `watch?v=` links),
//!   Vimeo, Twitch, Streamable, PeerTube, Odysee, Rumble, Dailymotion, SoundCloud, Spotify, Bandcamp
//! - Native theme-matched cached social cards: Bluesky, Reddit, Mastodon/Fediverse, X/Twitter
//! - Branded link cards (plus opt-in two-click iframes) for Instagram, TikTok, Facebook, Threads

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bw_bbcode::render::extract_timestamp_seconds;
use bw_bbcode::sanitize::sanitize_html;
use bw_core::blob::{BlobStore, embed_thumbnail_storage_key};
use bw_core::media::{detect_mirrorable_image_mime, strip_image_metadata};
use bw_core::plugin::{BoardwrightPlugin, PluginMetadata, PluginMigration};
use bw_core::ssrf::is_publicly_routable_ip;
use bw_db::error::DbError;
use bytes::Bytes;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use sqlx::{FromRow, PgPool};
use thiserror::Error;
use url::Url;

const MAX_FETCH_BYTES: usize = 512 * 1024;
const MAX_THUMB_BYTES: usize = 512 * 1024;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmbedMode {
    #[default]
    CachedThumbnails,
    TextOnly,
    Offline,
}

impl EmbedMode {
    #[must_use]
    pub fn from_setting(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text_only" | "text-only" => Self::TextOnly,
            "offline" | "off" => Self::Offline,
            _ => Self::CachedThumbnails,
        }
    }
}

#[derive(Clone, Default)]
pub struct EmbedOptions {
    pub mode: EmbedMode,
    pub fetch_metadata: bool,
    pub x_fallback_enabled: bool,
    pub x_fallback_base_url: Option<String>,
    pub enabled_providers: Vec<String>,
    pub allow_social_iframes: bool,
    pub base_path: String,
    pub blob_store: Option<Arc<dyn BlobStore>>,
}

impl std::fmt::Debug for EmbedOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbedOptions")
            .field("mode", &self.mode)
            .field("fetch_metadata", &self.fetch_metadata)
            .field("x_fallback_enabled", &self.x_fallback_enabled)
            .field("allow_social_iframes", &self.allow_social_iframes)
            .field("enabled_providers", &self.enabled_providers)
            .finish()
    }
}

impl EmbedOptions {
    #[must_use]
    pub fn is_provider_enabled(&self, provider: &str) -> bool {
        if self.enabled_providers.is_empty() {
            return true;
        }
        self.enabled_providers
            .iter()
            .any(|p| p.eq_ignore_ascii_case(provider))
    }

    #[must_use]
    pub fn allow_network_fetch(&self) -> bool {
        self.mode != EmbedMode::Offline && self.fetch_metadata
    }

    #[must_use]
    pub fn allow_thumbnail_cache(&self) -> bool {
        self.mode == EmbedMode::CachedThumbnails && self.fetch_metadata && self.blob_store.is_some()
    }

    fn local_thumb_url(&self, hash_hex: &str) -> String {
        let base = self.base_path.trim_end_matches('/');
        format!("{base}/media/embeds/{hash_hex}")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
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
    #[serde(default)]
    pub start_seconds: Option<u32>,
    #[serde(default)]
    pub embed_url: String,
    #[serde(default)]
    pub embed_host: String,
    #[serde(default)]
    pub embed_kind: String,
    #[serde(default)]
    pub local_thumbnail_url: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct BackfillEmbedsSummary {
    pub posts_scanned: u64,
    pub posts_updated: u64,
}

#[derive(Debug, Clone, FromRow)]
struct EmbedCacheRow {
    url_hash: Vec<u8>,
    canonical_url: String,
    provider: String,
    title: String,
    description: String,
    author_name: String,
    thumbnail_key: Option<String>,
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
            name: "Privacy-First Rich Embeds",
            version: "3.0.0",
            description: "Zero third-party page-load tracking: two-click media/audio facades, locally cached thumbnails, and native theme-matched social cards.",
            default_enabled: true,
        }
    }

    fn migrations(&self) -> Vec<PluginMigration> {
        vec![PluginMigration {
            version: 1,
            sql: "CREATE TABLE IF NOT EXISTS plg_embeds_cache (
                url_hash               BYTEA PRIMARY KEY,
                canonical_url          TEXT NOT NULL,
                provider               TEXT NOT NULL,
                title                  TEXT NOT NULL DEFAULT '',
                description            TEXT NOT NULL DEFAULT '',
                author_name            TEXT NOT NULL DEFAULT '',
                thumbnail_key          TEXT,
                thumbnail_byte_size    BIGINT NOT NULL DEFAULT 0,
                thumbnail_content_type TEXT NOT NULL DEFAULT '',
                last_accessed_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                card_json              JSONB NOT NULL DEFAULT '{}'::jsonb,
                status                 TEXT NOT NULL CHECK (status IN ('ok', 'failed', 'blocked')),
                fetched_at             TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                expires_at             TIMESTAMPTZ NOT NULL
            )",
        }]
    }
}

/// Validates URL scheme/credentials, resolves DNS, enforces globally routable IPs,
/// connects directly to the pinned IP, and follows up to 3 SSRF-validated redirects.
pub async fn validate_and_fetch_safe_bytes(
    raw_url: &str,
    max_bytes: usize,
) -> Result<(String, Vec<u8>), EmbedError> {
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
            .user_agent("Boardwright-Embeds/3.0")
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
            if buf.len().saturating_add(chunk.len()) > max_bytes {
                return Err(EmbedError::ResponseTooLarge);
            }
            buf.extend_from_slice(&chunk);
        }
        return Ok((current.to_string(), buf));
    }

    Err(EmbedError::TooManyRedirects)
}

pub async fn validate_and_fetch_safe_url(raw_url: &str) -> Result<(String, String), EmbedError> {
    let (final_url, buf) = validate_and_fetch_safe_bytes(raw_url, MAX_FETCH_BYTES).await?;
    Ok((final_url, String::from_utf8_lossy(&buf).into_owned()))
}

// ---------------------------------------------------------------------------
// Provider URL Extractors (BP-053)
// ---------------------------------------------------------------------------

#[must_use]
pub fn extract_youtube_id(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let id = if host == "youtu.be" {
        parsed.path_segments()?.next().map(ToOwned::to_owned)
    } else if matches!(
        host.as_str(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "www.youtube-nocookie.com"
    ) {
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

/// Extracts `(embed_url, embed_host, label, canonical_url)` for Twitch clips/VODs/channels.
#[must_use]
pub fn extract_twitch_embed(raw_url: &str) -> Option<(String, String, String, String)> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if host == "clips.twitch.tv" {
        let slug = segs.first().copied()?;
        if is_safe_token(slug, 4, 80) {
            return Some((
                format!("https://clips.twitch.tv/embed?clip={slug}"),
                "clips.twitch.tv".to_string(),
                format!("Twitch Clip: {slug}"),
                format!("https://clips.twitch.tv/{slug}"),
            ));
        }
    }
    if matches!(host.as_str(), "twitch.tv" | "www.twitch.tv" | "m.twitch.tv") {
        if segs.len() >= 3 && segs[1] == "clip" && is_safe_token(segs[2], 4, 80) {
            let slug = segs[2];
            return Some((
                format!("https://clips.twitch.tv/embed?clip={slug}"),
                "clips.twitch.tv".to_string(),
                format!("Twitch Clip ({})", segs[0]),
                format!("https://www.twitch.tv/{}/clip/{slug}", segs[0]),
            ));
        }
        if segs.len() >= 2 && segs[0] == "videos" && segs[1].bytes().all(|b| b.is_ascii_digit()) {
            let vid = segs[1];
            return Some((
                format!("https://player.twitch.tv/?video={vid}&autoplay=false"),
                "player.twitch.tv".to_string(),
                format!("Twitch VOD #{vid}"),
                format!("https://www.twitch.tv/videos/{vid}"),
            ));
        }
        if segs.len() == 1
            && is_safe_token(segs[0], 2, 32)
            && !matches!(segs[0], "directory" | "downloads" | "settings" | "login")
        {
            let ch = segs[0];
            return Some((
                format!("https://player.twitch.tv/?channel={ch}&autoplay=false"),
                "player.twitch.tv".to_string(),
                format!("Twitch Channel: {ch}"),
                format!("https://www.twitch.tv/{ch}"),
            ));
        }
    }
    None
}

#[must_use]
pub fn extract_streamable_id(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "streamable.com" && host != "www.streamable.com" {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    let code = if segs.first() == Some(&"e") {
        segs.get(1).copied()?
    } else {
        segs.first().copied()?
    };
    if (4..=16).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Some(code.to_string())
    } else {
        None
    }
}

/// Extracts `(host, video_id, canonical_url)` for PeerTube `/w/{id}` or `/videos/watch/{uuid}` URLs.
#[must_use]
pub fn extract_peertube(raw_url: &str) -> Option<(String, String, String)> {
    let parsed = Url::parse(raw_url).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    let vid = if segs.len() == 2 && segs[0] == "w" && is_safe_token(segs[1], 12, 64) {
        segs[1]
    } else if segs.len() == 3
        && segs[0] == "videos"
        && segs[1] == "watch"
        && is_safe_token(segs[2], 12, 64)
    {
        segs[2]
    } else {
        return None;
    };
    Some((
        host.clone(),
        vid.to_string(),
        format!("https://{host}/w/{vid}"),
    ))
}

#[must_use]
pub fn extract_dailymotion_id(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    let id = if host == "dai.ly" {
        segs.first().copied()?
    } else if (host == "dailymotion.com" || host == "www.dailymotion.com")
        && segs.len() >= 2
        && segs[0] == "video"
    {
        segs[1]
    } else {
        return None;
    };
    if (5..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Some(id.to_string())
    } else {
        None
    }
}

#[must_use]
pub fn extract_rumble_embed(raw_url: &str) -> Option<(String, String)> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "rumble.com" && host != "www.rumble.com" {
        return None;
    }
    let seg = parsed.path_segments()?.find(|s| !s.is_empty())?;
    if seg.starts_with('v') {
        let id = seg.split('-').next().unwrap_or("");
        if (5..=16).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Some((
                format!("https://rumble.com/embed/{id}/"),
                parsed.to_string(),
            ));
        }
    }
    None
}

#[must_use]
pub fn extract_odysee_embed(raw_url: &str) -> Option<(String, String)> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "odysee.com" && host != "www.odysee.com" {
        return None;
    }
    let path = parsed.path().trim_start_matches('/');
    if path.starts_with('@') && path.contains('/') && path.len() <= 200 {
        return Some((
            format!("https://odysee.com/$/embed/{path}"),
            format!("https://odysee.com/{path}"),
        ));
    }
    None
}

#[must_use]
pub fn extract_spotify_embed(raw_url: &str) -> Option<(String, String, String)> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "open.spotify.com" {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() >= 2
        && matches!(segs[0], "track" | "album" | "playlist" | "episode" | "show")
        && is_safe_token(segs[1], 16, 32)
    {
        let kind = segs[0];
        let id = segs[1];
        return Some((
            format!("https://open.spotify.com/embed/{kind}/{id}"),
            format!("Spotify {}", capitalize(kind)),
            format!("https://open.spotify.com/{kind}/{id}"),
        ));
    }
    None
}

#[must_use]
pub fn extract_soundcloud_url(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !matches!(
        host.as_str(),
        "soundcloud.com" | "www.soundcloud.com" | "m.soundcloud.com"
    ) {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() >= 2 {
        Some(format!("https://soundcloud.com/{}/{}", segs[0], segs[1]))
    } else {
        None
    }
}

#[must_use]
pub fn extract_bandcamp_url(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !host.ends_with(".bandcamp.com") {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() >= 2 && matches!(segs[0], "track" | "album") {
        Some(format!("https://{host}/{}/{}", segs[0], segs[1]))
    } else {
        None
    }
}

#[must_use]
pub fn extract_bluesky_post(raw_url: &str) -> Option<(String, String)> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "bsky.app" && host != "www.bsky.app" {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() >= 4 && segs[0] == "profile" && segs[2] == "post" {
        Some((segs[1].to_string(), segs[3].to_string()))
    } else {
        None
    }
}

#[must_use]
pub fn extract_reddit_post(raw_url: &str) -> Option<(String, String)> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !matches!(
        host.as_str(),
        "reddit.com" | "www.reddit.com" | "old.reddit.com" | "np.reddit.com"
    ) {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() >= 4 && segs[0] == "r" && segs[2] == "comments" {
        Some((segs[1].to_string(), parsed.to_string()))
    } else {
        None
    }
}

#[must_use]
pub fn extract_mastodon_post(raw_url: &str) -> Option<(String, String, String)> {
    let parsed = Url::parse(raw_url).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if matches!(
        host.as_str(),
        "youtube.com"
            | "www.youtube.com"
            | "tiktok.com"
            | "www.tiktok.com"
            | "threads.net"
            | "www.threads.net"
            | "medium.com"
            | "odysee.com"
    ) {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() == 2
        && segs[0].starts_with('@')
        && segs[0].len() >= 2
        && (6..=24).contains(&segs[1].len())
        && segs[1].bytes().all(|b| b.is_ascii_digit())
    {
        Some((
            host,
            segs[0].trim_start_matches('@').to_string(),
            segs[1].to_string(),
        ))
    } else {
        None
    }
}

/// Tracking-heavy social platforms: branded link card by default, opt-in two-click iframe only when enabled.
#[must_use]
pub fn extract_tracking_social(
    raw_url: &str,
) -> Option<(&'static str, &'static str, String, String)> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if matches!(host.as_str(), "instagram.com" | "www.instagram.com")
        && segs.len() >= 2
        && matches!(segs[0], "p" | "reel" | "tv")
        && is_safe_token(segs[1], 5, 40)
    {
        let canonical = format!("https://www.instagram.com/{}/{}/", segs[0], segs[1]);
        let embed = format!("https://www.instagram.com/{}/{}/embed", segs[0], segs[1]);
        return Some(("instagram", "www.instagram.com", embed, canonical));
    }
    if matches!(host.as_str(), "tiktok.com" | "www.tiktok.com")
        && segs.len() >= 3
        && segs[1] == "video"
        && segs[2].bytes().all(|b| b.is_ascii_digit())
    {
        let canonical = format!("https://www.tiktok.com/{}/video/{}", segs[0], segs[2]);
        let embed = format!("https://www.tiktok.com/embed/v2/{}", segs[2]);
        return Some(("tiktok", "www.tiktok.com", embed, canonical));
    }
    if matches!(
        host.as_str(),
        "facebook.com" | "www.facebook.com" | "m.facebook.com"
    ) && !segs.is_empty()
    {
        let canonical = parsed.to_string();
        let embed = format!(
            "https://www.facebook.com/plugins/post.php?href={}",
            url::form_urlencoded::byte_serialize(canonical.as_bytes()).collect::<String>()
        );
        return Some(("facebook", "www.facebook.com", embed, canonical));
    }
    if matches!(host.as_str(), "threads.net" | "www.threads.net")
        && segs.len() >= 3
        && segs[1] == "post"
        && is_safe_token(segs[2], 5, 40)
    {
        let canonical = format!("https://www.threads.net/{}/post/{}", segs[0], segs[2]);
        let embed = format!("{canonical}/embed");
        return Some(("threads", "www.threads.net", embed, canonical));
    }
    None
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

fn is_safe_token(s: &str, min_len: usize, max_len: usize) -> bool {
    (min_len..=max_len).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// Parses an FxTwitter-compatible JSON status payload into an `EmbedCardData` + optional thumb URL.
#[must_use]
pub fn parse_x_fallback_json(
    handle: &str,
    status_id: &str,
    raw_json: &str,
) -> Option<EmbedCardData> {
    parse_x_fallback_json_with_thumb(handle, status_id, raw_json).map(|(c, _)| c)
}

#[must_use]
pub fn parse_x_fallback_json_with_thumb(
    handle: &str,
    status_id: &str,
    raw_json: &str,
) -> Option<(EmbedCardData, Option<String>)> {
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

    let thumb_url = tweet
        .pointer("/media/photos/0/url")
        .and_then(Value::as_str)
        .or_else(|| {
            tweet
                .pointer("/media/videos/0/thumbnail_url")
                .and_then(Value::as_str)
        })
        .filter(|u| u.starts_with("https://"))
        .map(ToOwned::to_owned);

    let canonical_url = format!("https://x.com/{author_handle}/status/{status_id}");
    Some((
        EmbedCardData {
            canonical_url,
            provider: "x".to_string(),
            title: format!("{author_name} (@{author_handle})"),
            description: text.chars().take(600).collect(),
            status: "ok".to_string(),
            author_name: author_name.chars().take(80).collect(),
            author_handle: author_handle.chars().take(40).collect(),
            created_label: created_label.chars().take(64).collect(),
            quote_text,
            embed_kind: "social".to_string(),
            ..EmbedCardData::default()
        },
        thumb_url,
    ))
}

#[must_use]
pub fn parse_opengraph_metadata(html: &str) -> (String, String, String) {
    let (t, d, s, _) = parse_opengraph_metadata_with_image(html);
    (t, d, s)
}

#[must_use]
pub fn parse_opengraph_metadata_with_image(html: &str) -> (String, String, String, Option<String>) {
    let mut title = String::new();
    let mut description = String::new();
    let mut site_name = String::new();
    let mut og_image: Option<String> = None;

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
            } else if (lower.contains("property=\"og:image\"")
                || lower.contains("name=\"twitter:image\""))
                && og_image.is_none()
                && content.starts_with("https://")
            {
                og_image = Some(content);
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
        og_image,
    )
}

fn parse_oembed_json(raw_json: &str) -> (String, String, Option<String>) {
    let Ok(val) = serde_json::from_str::<Value>(raw_json) else {
        return (String::new(), String::new(), None);
    };
    let title = val
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(180)
        .collect();
    let author = val
        .get("author_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(80)
        .collect();
    let thumb = val
        .get("thumbnail_url")
        .and_then(Value::as_str)
        .filter(|u| u.starts_with("https://"))
        .map(ToOwned::to_owned);
    (title, author, thumb)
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

fn sha256_url(url: &str) -> (Vec<u8>, String) {
    let mut hasher = Sha256::new();
    hasher.update(url.as_bytes());
    let raw = hasher.finalize().to_vec();
    let hex_str = hex::encode(&raw);
    (raw, hex_str)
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
                mode: if fetch_metadata {
                    EmbedMode::CachedThumbnails
                } else {
                    EmbedMode::Offline
                },
                fetch_metadata,
                x_fallback_enabled: fetch_metadata,
                ..EmbedOptions::default()
            },
        )
        .await
    }

    pub async fn get_or_resolve_with_options(
        pool: &PgPool,
        raw_url: &str,
        opts: &EmbedOptions,
    ) -> Result<Option<EmbedCardData>, DbError> {
        // 1. YouTube (with canonical watch?v= link, ?t= start timestamp, real oEmbed title & local thumb)
        if let Some(yt_id) = extract_youtube_id(raw_url) {
            if !opts.is_provider_enabled("youtube") {
                return Ok(None);
            }
            let start = extract_timestamp_seconds(raw_url).filter(|&s| s > 0);
            let canonical = match start {
                Some(s) => format!("https://www.youtube.com/watch?v={yt_id}&t={s}s"),
                None => format!("https://www.youtube.com/watch?v={yt_id}"),
            };
            let oembed_url = format!(
                "https://www.youtube.com/oembed?url=https://www.youtube.com/watch?v={yt_id}&format=json"
            );
            let mut card = EmbedCardData {
                canonical_url: canonical.clone(),
                provider: "youtube".to_string(),
                title: "YouTube Video".to_string(),
                description: String::new(),
                status: "ok".to_string(),
                author_name: "YouTube".to_string(),
                video_id: yt_id.clone(),
                start_seconds: start,
                embed_url: match start {
                    Some(s) => {
                        format!(
                            "https://www.youtube-nocookie.com/embed/{yt_id}?autoplay=1&start={s}"
                        )
                    }
                    None => format!("https://www.youtube-nocookie.com/embed/{yt_id}?autoplay=1"),
                },
                embed_host: "youtube-nocookie.com".to_string(),
                embed_kind: "video".to_string(),
                ..EmbedCardData::default()
            };
            Self::enrich_via_oembed_cache(
                pool,
                &format!("https://www.youtube.com/watch?v={yt_id}"),
                &oembed_url,
                &mut card,
                opts,
            )
            .await?;
            return Ok(Some(card));
        }

        // 2. Vimeo
        if let Some(vimeo_id) = extract_vimeo_id(raw_url) {
            if !opts.is_provider_enabled("vimeo") {
                return Ok(None);
            }
            let start = extract_timestamp_seconds(raw_url).filter(|&s| s > 0);
            let canonical = match start {
                Some(s) => format!("https://vimeo.com/{vimeo_id}#t={s}s"),
                None => format!("https://vimeo.com/{vimeo_id}"),
            };
            let oembed_url =
                format!("https://vimeo.com/api/oembed.json?url=https://vimeo.com/{vimeo_id}");
            let mut card = EmbedCardData {
                canonical_url: canonical,
                provider: "vimeo".to_string(),
                title: "Vimeo Video".to_string(),
                status: "ok".to_string(),
                author_name: "Vimeo".to_string(),
                video_id: vimeo_id.clone(),
                start_seconds: start,
                embed_url: match start {
                    Some(s) => format!("https://player.vimeo.com/video/{vimeo_id}?dnt=1#t={s}s"),
                    None => format!("https://player.vimeo.com/video/{vimeo_id}?dnt=1"),
                },
                embed_host: "player.vimeo.com".to_string(),
                embed_kind: "video".to_string(),
                ..EmbedCardData::default()
            };
            Self::enrich_via_oembed_cache(
                pool,
                &format!("https://vimeo.com/{vimeo_id}"),
                &oembed_url,
                &mut card,
                opts,
            )
            .await?;
            return Ok(Some(card));
        }

        // 3. Twitch
        if let Some((embed_url, host, title, canonical)) = extract_twitch_embed(raw_url) {
            if !opts.is_provider_enabled("twitch") {
                return Ok(None);
            }
            return Ok(Some(EmbedCardData {
                canonical_url: canonical,
                provider: "twitch".to_string(),
                title,
                status: "ok".to_string(),
                author_name: "Twitch".to_string(),
                embed_url,
                embed_host: host,
                embed_kind: "video".to_string(),
                ..EmbedCardData::default()
            }));
        }

        // 4. Streamable
        if let Some(code) = extract_streamable_id(raw_url) {
            if !opts.is_provider_enabled("streamable") {
                return Ok(None);
            }
            let canonical = format!("https://streamable.com/{code}");
            let oembed_url = format!("https://api.streamable.com/oembed.json?url={canonical}");
            let mut card = EmbedCardData {
                canonical_url: canonical.clone(),
                provider: "streamable".to_string(),
                title: "Streamable Video".to_string(),
                status: "ok".to_string(),
                author_name: "Streamable".to_string(),
                embed_url: format!("https://streamable.com/e/{code}"),
                embed_host: "streamable.com".to_string(),
                embed_kind: "video".to_string(),
                ..EmbedCardData::default()
            };
            Self::enrich_via_oembed_cache(pool, &canonical, &oembed_url, &mut card, opts).await?;
            return Ok(Some(card));
        }

        // 5. PeerTube
        if let Some((host, vid, canonical)) = extract_peertube(raw_url) {
            if !opts.is_provider_enabled("peertube") {
                return Ok(None);
            }
            let oembed_url = format!("https://{host}/services/oembed?url={canonical}");
            let mut card = EmbedCardData {
                canonical_url: canonical.clone(),
                provider: "peertube".to_string(),
                title: format!("PeerTube Video ({host})"),
                status: "ok".to_string(),
                author_name: host.clone(),
                embed_url: format!("https://{host}/videos/embed/{vid}"),
                embed_host: host,
                embed_kind: "video".to_string(),
                ..EmbedCardData::default()
            };
            Self::enrich_via_oembed_cache(pool, &canonical, &oembed_url, &mut card, opts).await?;
            return Ok(Some(card));
        }

        // 6. Dailymotion
        if let Some(id) = extract_dailymotion_id(raw_url) {
            if !opts.is_provider_enabled("dailymotion") {
                return Ok(None);
            }
            return Ok(Some(EmbedCardData {
                canonical_url: format!("https://www.dailymotion.com/video/{id}"),
                provider: "dailymotion".to_string(),
                title: "Dailymotion Video".to_string(),
                status: "ok".to_string(),
                author_name: "Dailymotion".to_string(),
                embed_url: format!("https://geo.dailymotion.com/player.html?video={id}"),
                embed_host: "geo.dailymotion.com".to_string(),
                embed_kind: "video".to_string(),
                ..EmbedCardData::default()
            }));
        }

        // 7. Rumble & Odysee
        if let Some((embed_url, canonical)) = extract_rumble_embed(raw_url) {
            if !opts.is_provider_enabled("rumble") {
                return Ok(None);
            }
            return Ok(Some(EmbedCardData {
                canonical_url: canonical,
                provider: "rumble".to_string(),
                title: "Rumble Video".to_string(),
                status: "ok".to_string(),
                author_name: "Rumble".to_string(),
                embed_url,
                embed_host: "rumble.com".to_string(),
                embed_kind: "video".to_string(),
                ..EmbedCardData::default()
            }));
        }
        if let Some((embed_url, canonical)) = extract_odysee_embed(raw_url) {
            if !opts.is_provider_enabled("odysee") {
                return Ok(None);
            }
            return Ok(Some(EmbedCardData {
                canonical_url: canonical,
                provider: "odysee".to_string(),
                title: "Odysee Video".to_string(),
                status: "ok".to_string(),
                author_name: "Odysee".to_string(),
                embed_url,
                embed_host: "odysee.com".to_string(),
                embed_kind: "video".to_string(),
                ..EmbedCardData::default()
            }));
        }

        // 8. Audio providers: Spotify, SoundCloud, Bandcamp
        if let Some((embed_url, title, canonical)) = extract_spotify_embed(raw_url) {
            if !opts.is_provider_enabled("spotify") {
                return Ok(None);
            }
            let oembed_url = format!("https://open.spotify.com/oembed?url={canonical}");
            let mut card = EmbedCardData {
                canonical_url: canonical.clone(),
                provider: "spotify".to_string(),
                title,
                status: "ok".to_string(),
                author_name: "Spotify".to_string(),
                embed_url,
                embed_host: "open.spotify.com".to_string(),
                embed_kind: "audio".to_string(),
                ..EmbedCardData::default()
            };
            Self::enrich_via_oembed_cache(pool, &canonical, &oembed_url, &mut card, opts).await?;
            return Ok(Some(card));
        }
        if let Some(canonical) = extract_soundcloud_url(raw_url) {
            if !opts.is_provider_enabled("soundcloud") {
                return Ok(None);
            }
            let encoded: String =
                url::form_urlencoded::byte_serialize(canonical.as_bytes()).collect();
            let oembed_url = format!("https://soundcloud.com/oembed?format=json&url={encoded}");
            let mut card = EmbedCardData {
                canonical_url: canonical.clone(),
                provider: "soundcloud".to_string(),
                title: "SoundCloud Audio".to_string(),
                status: "ok".to_string(),
                author_name: "SoundCloud".to_string(),
                embed_url: format!("https://w.soundcloud.com/player/?url={encoded}&visual=false"),
                embed_host: "w.soundcloud.com".to_string(),
                embed_kind: "audio".to_string(),
                ..EmbedCardData::default()
            };
            Self::enrich_via_oembed_cache(pool, &canonical, &oembed_url, &mut card, opts).await?;
            return Ok(Some(card));
        }
        if let Some(canonical) = extract_bandcamp_url(raw_url) {
            if !opts.is_provider_enabled("bandcamp") {
                return Ok(None);
            }
            return Ok(Some(EmbedCardData {
                canonical_url: canonical,
                provider: "bandcamp".to_string(),
                title: "Bandcamp Release".to_string(),
                status: "ok".to_string(),
                author_name: "Bandcamp".to_string(),
                embed_kind: "card".to_string(),
                ..EmbedCardData::default()
            }));
        }

        // 9. Native cached social cards: Bluesky, Reddit, Mastodon, X/Twitter
        if let Some((handle, rkey)) = extract_bluesky_post(raw_url) {
            if !opts.is_provider_enabled("bluesky") {
                return Ok(None);
            }
            let canonical = format!("https://bsky.app/profile/{handle}/post/{rkey}");
            let oembed_url = format!("https://embed.bsky.app/oembed?url={canonical}");
            let mut card = EmbedCardData {
                canonical_url: canonical.clone(),
                provider: "bluesky".to_string(),
                title: format!("@{handle} on Bluesky"),
                author_name: handle.clone(),
                author_handle: handle,
                status: "ok".to_string(),
                embed_kind: "social".to_string(),
                ..EmbedCardData::default()
            };
            Self::enrich_via_oembed_cache(pool, &canonical, &oembed_url, &mut card, opts).await?;
            return Ok(Some(card));
        }
        if let Some((sub, canonical)) = extract_reddit_post(raw_url) {
            if !opts.is_provider_enabled("reddit") {
                return Ok(None);
            }
            let encoded: String =
                url::form_urlencoded::byte_serialize(canonical.as_bytes()).collect();
            let oembed_url = format!("https://www.reddit.com/oembed?url={encoded}");
            let mut card = EmbedCardData {
                canonical_url: canonical.clone(),
                provider: "reddit".to_string(),
                title: format!("r/{sub} Discussion"),
                author_name: format!("r/{sub}"),
                status: "ok".to_string(),
                embed_kind: "social".to_string(),
                ..EmbedCardData::default()
            };
            Self::enrich_via_oembed_cache(pool, &canonical, &oembed_url, &mut card, opts).await?;
            return Ok(Some(card));
        }
        if let Some((host, user, status_id)) = extract_mastodon_post(raw_url) {
            if !opts.is_provider_enabled("mastodon") {
                return Ok(None);
            }
            let canonical = format!("https://{host}/@{user}/{status_id}");
            let mut card = EmbedCardData {
                canonical_url: canonical.clone(),
                provider: "mastodon".to_string(),
                title: format!("@{user}@{host}"),
                author_name: user.clone(),
                author_handle: format!("{user}@{host}"),
                status: "ok".to_string(),
                embed_kind: "social".to_string(),
                ..EmbedCardData::default()
            };
            if opts.allow_network_fetch() {
                Self::enrich_via_opengraph_cache(pool, &canonical, &mut card, opts).await?;
            }
            return Ok(Some(card));
        }
        if let Some((handle, status_id)) = extract_x_status(raw_url) {
            if !opts.is_provider_enabled("x") {
                return Ok(None);
            }
            return Self::resolve_x_status(pool, &handle, &status_id, opts).await;
        }

        // 10. Tracking-heavy social platforms: branded link card by default, opt-in two-click iframe
        if let Some((prov, host, embed_url, canonical)) = extract_tracking_social(raw_url) {
            if !opts.is_provider_enabled(prov) {
                return Ok(None);
            }
            let label = capitalize(prov);
            let mut card = EmbedCardData {
                canonical_url: canonical,
                provider: prov.to_string(),
                title: format!("{label} Post"),
                author_name: label,
                status: "ok".to_string(),
                embed_kind: if opts.allow_social_iframes {
                    "social".to_string()
                } else {
                    "card".to_string()
                },
                ..EmbedCardData::default()
            };
            if opts.allow_social_iframes {
                card.embed_url = embed_url;
                card.embed_host = host.to_string();
            }
            return Ok(Some(card));
        }

        // 11. Generic OpenGraph link card (only when network metadata fetching is enabled)
        if !opts.allow_network_fetch() {
            return Ok(None);
        }
        let (hash, hash_hex) = sha256_url(raw_url);
        if let Some(row) = Self::load_cached(pool, &hash).await? {
            if row.status == "ok" {
                return Ok(Some(card_from_cache_row(row, opts)));
            }
            return Ok(None);
        }

        let (status, canonical, provider, title, description, og_image, ttl_mins) =
            match validate_and_fetch_safe_url(raw_url).await {
                Ok((final_url, body)) => {
                    let (t, d, site, img) = parse_opengraph_metadata_with_image(&body);
                    let prov = if site.is_empty() {
                        Url::parse(&final_url)
                            .ok()
                            .and_then(|u| u.host_str().map(ToOwned::to_owned))
                            .unwrap_or_else(|| "link".to_string())
                    } else {
                        site
                    };
                    let final_title = if t.is_empty() { final_url.clone() } else { t };
                    ("ok", final_url, prov, final_title, d, img, 24 * 60)
                }
                Err(EmbedError::SsrfBlocked | EmbedError::InvalidUrl(_)) => (
                    "blocked",
                    raw_url.to_string(),
                    "blocked".to_string(),
                    String::new(),
                    String::new(),
                    None,
                    24 * 60,
                ),
                Err(_) => (
                    "failed",
                    raw_url.to_string(),
                    "failed".to_string(),
                    String::new(),
                    String::new(),
                    None,
                    15,
                ),
            };

        let thumb_saved = if status == "ok" {
            Self::maybe_cache_thumbnail(og_image.as_deref(), &hash_hex, opts).await
        } else {
            None
        };

        Self::store_cache(
            pool,
            &hash,
            &canonical,
            &provider,
            &title,
            &description,
            "",
            thumb_saved.as_ref().map(|(k, _, _)| k.as_str()),
            thumb_saved.as_ref().map_or(0, |(_, sz, _)| *sz),
            thumb_saved.as_ref().map_or("", |(_, _, ct)| ct.as_str()),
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
                embed_kind: "card".to_string(),
                local_thumbnail_url: if thumb_saved.is_some() {
                    opts.local_thumb_url(&hash_hex)
                } else {
                    String::new()
                },
                ..EmbedCardData::default()
            }))
        } else {
            Ok(None)
        }
    }

    async fn enrich_via_oembed_cache(
        pool: &PgPool,
        cache_key_url: &str,
        oembed_url: &str,
        card: &mut EmbedCardData,
        opts: &EmbedOptions,
    ) -> Result<(), DbError> {
        let (hash, hash_hex) = sha256_url(cache_key_url);
        if let Some(row) = Self::load_cached(pool, &hash).await? {
            if row.status == "ok" {
                if !row.title.is_empty() {
                    card.title = row.title;
                }
                if !row.author_name.is_empty() {
                    card.author_name = row.author_name;
                }
                if !row.description.is_empty() {
                    card.description = row.description;
                }
                if row.thumbnail_key.is_some() && opts.mode == EmbedMode::CachedThumbnails {
                    card.local_thumbnail_url = opts.local_thumb_url(&hash_hex);
                }
            }
            return Ok(());
        }
        if !opts.allow_network_fetch() {
            return Ok(());
        }
        match validate_and_fetch_safe_url(oembed_url).await {
            Ok((_, body)) => {
                let (title, author, thumb_url) = parse_oembed_json(&body);
                if !title.is_empty() {
                    card.title = title;
                }
                if !author.is_empty() {
                    card.author_name = author;
                }
                let thumb_saved =
                    Self::maybe_cache_thumbnail(thumb_url.as_deref(), &hash_hex, opts).await;
                if thumb_saved.is_some() {
                    card.local_thumbnail_url = opts.local_thumb_url(&hash_hex);
                }
                Self::store_cache(
                    pool,
                    &hash,
                    &card.canonical_url,
                    &card.provider,
                    &card.title,
                    &card.description,
                    &card.author_name,
                    thumb_saved.as_ref().map(|(k, _, _)| k.as_str()),
                    thumb_saved.as_ref().map_or(0, |(_, sz, _)| *sz),
                    thumb_saved.as_ref().map_or("", |(_, _, ct)| ct.as_str()),
                    Value::Object(Default::default()),
                    "ok",
                    24 * 60,
                )
                .await?;
            }
            Err(_) => {
                Self::store_cache(
                    pool,
                    &hash,
                    &card.canonical_url,
                    &card.provider,
                    &card.title,
                    "",
                    &card.author_name,
                    None,
                    0,
                    "",
                    Value::Object(Default::default()),
                    "failed",
                    15,
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn enrich_via_opengraph_cache(
        pool: &PgPool,
        canonical: &str,
        card: &mut EmbedCardData,
        opts: &EmbedOptions,
    ) -> Result<(), DbError> {
        let (hash, hash_hex) = sha256_url(canonical);
        if let Some(row) = Self::load_cached(pool, &hash).await? {
            if row.status == "ok" {
                if !row.title.is_empty() {
                    card.title = row.title;
                }
                if !row.description.is_empty() {
                    card.description = row.description;
                }
                if row.thumbnail_key.is_some() && opts.mode == EmbedMode::CachedThumbnails {
                    card.local_thumbnail_url = opts.local_thumb_url(&hash_hex);
                }
            }
            return Ok(());
        }
        if let Ok((_, body)) = validate_and_fetch_safe_url(canonical).await {
            let (t, d, _, img) = parse_opengraph_metadata_with_image(&body);
            if !t.is_empty() {
                card.title = t;
            }
            if !d.is_empty() {
                card.description = d;
            }
            let thumb_saved = Self::maybe_cache_thumbnail(img.as_deref(), &hash_hex, opts).await;
            if thumb_saved.is_some() {
                card.local_thumbnail_url = opts.local_thumb_url(&hash_hex);
            }
            Self::store_cache(
                pool,
                &hash,
                canonical,
                &card.provider,
                &card.title,
                &card.description,
                &card.author_name,
                thumb_saved.as_ref().map(|(k, _, _)| k.as_str()),
                thumb_saved.as_ref().map_or(0, |(_, sz, _)| *sz),
                thumb_saved.as_ref().map_or("", |(_, _, ct)| ct.as_str()),
                Value::Object(Default::default()),
                "ok",
                24 * 60,
            )
            .await?;
        }
        Ok(())
    }

    async fn maybe_cache_thumbnail(
        thumb_url: Option<&str>,
        hash_hex: &str,
        opts: &EmbedOptions,
    ) -> Option<(String, i64, String)> {
        if !opts.allow_thumbnail_cache() {
            return None;
        }
        let store = opts.blob_store.as_ref()?;
        let url = thumb_url?;
        let (_, raw_bytes) = validate_and_fetch_safe_bytes(url, MAX_THUMB_BYTES)
            .await
            .ok()?;
        let (mime, ext) = detect_mirrorable_image_mime(&raw_bytes)?;
        let stripped = strip_image_metadata(mime, &raw_bytes);
        let key = embed_thumbnail_storage_key(hash_hex, ext);
        let size = i64::try_from(stripped.len()).unwrap_or(0);
        store.put(&key, Bytes::from(stripped)).await.ok()?;
        Some((key, size, mime.to_string()))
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
            status: "ok".to_string(),
            author_name: handle.to_string(),
            author_handle: handle.to_string(),
            embed_kind: "social".to_string(),
            ..EmbedCardData::default()
        };

        if opts.mode == EmbedMode::Offline || (!opts.x_fallback_enabled && !opts.fetch_metadata) {
            return Ok(Some(fallback_card));
        }

        let (hash, hash_hex) = sha256_url(&canonical);
        if let Some(row) = Self::load_cached(pool, &hash).await? {
            if row.status == "ok" {
                return Ok(Some(card_from_cache_row(row, opts)));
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
                if let Some((mut card, thumb_url)) =
                    parse_x_fallback_json_with_thumb(handle, status_id, &body)
                {
                    let thumb_saved =
                        Self::maybe_cache_thumbnail(thumb_url.as_deref(), &hash_hex, opts).await;
                    if thumb_saved.is_some() {
                        card.local_thumbnail_url = opts.local_thumb_url(&hash_hex);
                    }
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
                        thumb_saved.as_ref().map(|(k, _, _)| k.as_str()),
                        thumb_saved.as_ref().map_or(0, |(_, sz, _)| *sz),
                        thumb_saved.as_ref().map_or("", |(_, _, ct)| ct.as_str()),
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
                    None,
                    0,
                    "",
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
                    None,
                    0,
                    "",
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
            "SELECT url_hash, canonical_url, provider, title, description, author_name,
                    thumbnail_key, card_json, status, expires_at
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
        thumbnail_key: Option<&str>,
        thumbnail_byte_size: i64,
        thumbnail_content_type: &str,
        card_json: Value,
        status: &str,
        ttl_mins: i64,
    ) -> Result<(), DbError> {
        let expires_at = Utc::now() + ChronoDuration::minutes(ttl_mins);
        sqlx::query(
            "INSERT INTO plg_embeds_cache (
                url_hash, canonical_url, provider, title, description, author_name,
                thumbnail_key, thumbnail_byte_size, thumbnail_content_type, last_accessed_at,
                card_json, status, fetched_at, expires_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, NOW(), $10, $11, NOW(), $12)
             ON CONFLICT (url_hash) DO UPDATE
             SET canonical_url = EXCLUDED.canonical_url,
                 provider = EXCLUDED.provider,
                 title = EXCLUDED.title,
                 description = EXCLUDED.description,
                 author_name = EXCLUDED.author_name,
                 thumbnail_key = COALESCE(EXCLUDED.thumbnail_key, plg_embeds_cache.thumbnail_key),
                 thumbnail_byte_size = CASE WHEN EXCLUDED.thumbnail_key IS NOT NULL THEN EXCLUDED.thumbnail_byte_size ELSE plg_embeds_cache.thumbnail_byte_size END,
                 thumbnail_content_type = CASE WHEN EXCLUDED.thumbnail_key IS NOT NULL THEN EXCLUDED.thumbnail_content_type ELSE plg_embeds_cache.thumbnail_content_type END,
                 last_accessed_at = NOW(),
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
        .bind(thumbnail_key)
        .bind(thumbnail_byte_size)
        .bind(thumbnail_content_type)
        .bind(card_json)
        .bind(status)
        .bind(expires_at)
        .execute(pool)
        .await?;
        Ok(())
    }
}

fn card_from_cache_row(row: EmbedCacheRow, opts: &EmbedOptions) -> EmbedCardData {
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
    let local_thumbnail_url =
        if row.thumbnail_key.is_some() && opts.mode == EmbedMode::CachedThumbnails {
            opts.local_thumb_url(&hex::encode(&row.url_hash))
        } else {
            String::new()
        };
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
        local_thumbnail_url,
        ..EmbedCardData::default()
    }
}

#[must_use]
pub fn render_embed_card_html(card: &EmbedCardData) -> String {
    // Strictly local thumbnail only (never external URLs on page load!)
    let thumb_html = if card.local_thumbnail_url.starts_with('/') {
        format!(
            "<div class=\"bw-embed-thumb\"><img class=\"bw-embed-thumb-img\" src=\"{}\" alt=\"{}\" loading=\"lazy\"></div>",
            html_esc(&card.local_thumbnail_url),
            html_esc(&card.title),
        )
    } else {
        String::new()
    };

    match card.provider.as_str() {
        "youtube" if !card.video_id.is_empty() => {
            let start_attr = card
                .start_seconds
                .filter(|&s| s > 0)
                .map(|s| format!(" data-bw-start=\"{s}\""))
                .unwrap_or_default();
            let author_sub = if !card.author_name.is_empty() && card.author_name != "YouTube" {
                format!(
                    "<span class=\"bw-embed-time\">{}</span>",
                    html_esc(&card.author_name)
                )
            } else {
                String::new()
            };
            format!(
                "<div class=\"bw-embed-card bw-embed-yt bw-embed-video\" data-bw-embed=\"youtube\" data-bw-yt-id=\"{}\"{start_attr} data-bw-embed-host=\"youtube-nocookie.com\" data-bw-embed-kind=\"video\">\
                 <div class=\"bw-embed-header\"><span class=\"bw-embed-badge\">YouTube</span><span class=\"bw-embed-author\">{}</span>{author_sub}</div>\
                 {thumb_html}\
                 <div class=\"bw-embed-play\" role=\"button\" tabindex=\"0\">&#9654; Click to load player from youtube-nocookie.com</div>\
                 <div class=\"bw-embed-footer\"><a class=\"bw-embed-link\" href=\"{}\" target=\"_blank\">Watch on YouTube</a></div>\
                 </div>",
                html_esc(&card.video_id),
                html_esc(&card.title),
                html_esc(&card.canonical_url),
            )
        }
        "vimeo" if !card.video_id.is_empty() => {
            let start_attr = card
                .start_seconds
                .filter(|&s| s > 0)
                .map(|s| format!(" data-bw-start=\"{s}\""))
                .unwrap_or_default();
            format!(
                "<div class=\"bw-embed-card bw-embed-vimeo bw-embed-video\" data-bw-embed=\"vimeo\" data-bw-vimeo-id=\"{}\"{start_attr} data-bw-embed-host=\"player.vimeo.com\" data-bw-embed-kind=\"video\">\
                 <div class=\"bw-embed-header\"><span class=\"bw-embed-badge\">Vimeo</span><span class=\"bw-embed-author\">{}</span></div>\
                 {thumb_html}\
                 <div class=\"bw-embed-play\" role=\"button\" tabindex=\"0\">&#9654; Click to load player from player.vimeo.com</div>\
                 <div class=\"bw-embed-footer\"><a class=\"bw-embed-link\" href=\"{}\" target=\"_blank\">Watch on Vimeo</a></div>\
                 </div>",
                html_esc(&card.video_id),
                html_esc(&card.title),
                html_esc(&card.canonical_url),
            )
        }
        _ if !card.embed_url.is_empty() && !card.embed_host.is_empty() => {
            let kind = if card.embed_kind.is_empty() {
                "video"
            } else {
                card.embed_kind.as_str()
            };
            let kind_class = match kind {
                "audio" => "bw-embed-audio",
                "social" => "bw-embed-social",
                _ => "bw-embed-video",
            };
            let badge = capitalize(&card.provider);
            let play_label = if kind == "social" {
                format!(
                    "&#9654; Click to load external embed from {} (may set third-party cookies)",
                    html_esc(&card.embed_host)
                )
            } else {
                format!(
                    "&#9654; Click to load player from {}",
                    html_esc(&card.embed_host)
                )
            };
            format!(
                "<div class=\"bw-embed-card {kind_class}\" data-bw-embed=\"{}\" data-bw-embed-url=\"{}\" data-bw-embed-host=\"{}\" data-bw-embed-kind=\"{kind}\">\
                 <div class=\"bw-embed-header\"><span class=\"bw-embed-badge\">{badge}</span><span class=\"bw-embed-author\">{}</span></div>\
                 {thumb_html}\
                 <div class=\"bw-embed-play\" role=\"button\" tabindex=\"0\">{play_label}</div>\
                 <div class=\"bw-embed-footer\"><a class=\"bw-embed-link\" href=\"{}\" target=\"_blank\">Open on {badge}</a></div>\
                 </div>",
                html_esc(&card.provider),
                html_esc(&card.embed_url),
                html_esc(&card.embed_host),
                html_esc(&card.title),
                html_esc(&card.canonical_url),
            )
        }
        "x" | "bluesky" | "reddit" | "mastodon" => {
            let badge = match card.provider.as_str() {
                "x" => "X",
                "bluesky" => "Bluesky",
                "reddit" => "Reddit",
                _ => "Fediverse",
            };
            let extra_cls = if card.provider == "x" {
                "bw-embed-x bw-embed-social"
            } else {
                "bw-embed-social"
            };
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
                "<div class=\"bw-embed-card {extra_cls}\" data-bw-embed=\"{}\">\
                 <div class=\"bw-embed-header\"><span class=\"bw-embed-badge\">{badge}</span><span class=\"bw-embed-author\">{author}</span>{handle_span}{time_span}</div>\
                 {thumb_html}{body_div}{quote_div}\
                 <div class=\"bw-embed-footer\"><a class=\"bw-embed-link\" href=\"{}\" target=\"_blank\">View post on {badge}</a></div>\
                 </div>",
                html_esc(&card.provider),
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
                 {thumb_html}{desc_div}\
                 <div class=\"bw-embed-footer\"><a class=\"bw-embed-link\" href=\"{}\" target=\"_blank\">{}</a></div>\
                 </div>",
                html_esc(&card.provider),
                html_esc(&capitalize(&card.provider)),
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
            mode: if fetch_metadata {
                EmbedMode::CachedThumbnails
            } else {
                EmbedMode::Offline
            },
            fetch_metadata,
            x_fallback_enabled: fetch_metadata,
            ..EmbedOptions::default()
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
    fn extracts_youtube_vimeo_twitch_streamable_peertube_audio_and_social_urls() {
        assert_eq!(
            extract_youtube_id("https://youtu.be/dQw4w9WgXcQ?t=42"),
            Some("dQw4w9WgXcQ".to_string())
        );
        assert_eq!(
            extract_timestamp_seconds("https://youtu.be/dQw4w9WgXcQ?t=1m30s"),
            Some(90)
        );
        assert_eq!(
            extract_youtube_id("https://www.youtube.com/shorts/abcDEF12345"),
            Some("abcDEF12345".to_string())
        );
        assert_eq!(
            extract_vimeo_id("https://vimeo.com/123456789#t=45s"),
            Some("123456789".to_string())
        );
        assert!(extract_twitch_embed("https://clips.twitch.tv/CoolClipSlug123").is_some());
        assert!(extract_twitch_embed("https://www.twitch.tv/videos/1234567890").is_some());
        assert_eq!(
            extract_streamable_id("https://streamable.com/abc123"),
            Some("abc123".to_string())
        );
        assert!(extract_peertube("https://peertube.example.org/w/a1b2c3d4e5f6g7h8").is_some());
        assert_eq!(
            extract_dailymotion_id("https://dai.ly/x8abcde"),
            Some("x8abcde".to_string())
        );
        assert!(
            extract_spotify_embed("https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT")
                .is_some()
        );
        assert!(extract_soundcloud_url("https://soundcloud.com/artist/track-name").is_some());
        assert!(extract_bandcamp_url("https://artist.bandcamp.com/album/demo").is_some());
        assert!(
            extract_bluesky_post("https://bsky.app/profile/alice.bsky.social/post/3kabc123")
                .is_some()
        );
        assert!(
            extract_reddit_post("https://www.reddit.com/r/rust/comments/abc123/hello_world/")
                .is_some()
        );
        assert!(extract_mastodon_post("https://mastodon.social/@alice/112233445566").is_some());
        assert!(extract_tracking_social("https://www.instagram.com/p/Cx123456789/").is_some());
        assert!(
            extract_x_status("https://x.com/rustlang/status/1899123456789012345?s=20").is_some()
        );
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
    fn sanitized_youtube_card_uses_watch_url_preserves_start_and_has_zero_iframes() {
        let good = EmbedCardData {
            canonical_url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=90s".to_string(),
            provider: "youtube".to_string(),
            title: "Demo Video".to_string(),
            status: "ok".to_string(),
            author_name: "Demo Channel".to_string(),
            video_id: "dQw4w9WgXcQ".to_string(),
            start_seconds: Some(90),
            embed_host: "youtube-nocookie.com".to_string(),
            embed_kind: "video".to_string(),
            local_thumbnail_url: "/media/embeds/abcdef0123456789".to_string(),
            ..EmbedCardData::default()
        };
        let rendered = sanitize_html(&render_embed_card_html(&good));
        assert!(rendered.contains("data-bw-yt-id=\"dQw4w9WgXcQ\""));
        assert!(rendered.contains("data-bw-start=\"90\""));
        assert!(rendered.contains("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        assert!(!rendered.contains("youtube-nocookie.com/embed/"));
        assert!(rendered.contains("/media/embeds/abcdef0123456789"));
        assert!(!rendered.contains("<iframe"));

        let hostile = "<div class=\"bw-embed-card bw-embed-yt\" data-bw-yt-id=\"../../evil?x=1\" data-bw-embed-url=\"javascript:alert(1)\"></div>";
        let cleaned = sanitize_html(hostile);
        assert!(!cleaned.contains("data-bw-yt-id="));
        assert!(!cleaned.contains("data-bw-embed-url="));
    }
}
