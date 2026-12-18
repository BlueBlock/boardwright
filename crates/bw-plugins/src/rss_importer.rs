//! First-party `bw-rss-importer` plugin (`PLG-001`):
//! Opt-in RSS 2.0 / Atom 1.0 feed importer with SSRF-pinned fetching, GUID/URL deduplication,
//! `ammonia` HTML sanitization, and scheduled polling via `scheduled_tasks`.

use std::net::SocketAddr;
use std::time::Duration;

use async_trait::async_trait;
use bw_bbcode::sanitize::sanitize_html;
use bw_core::plugin::{BoardwrightPlugin, PluginJobDef, PluginMetadata, PluginMigration};
use bw_core::ssrf::is_publicly_routable_ip;
use bw_core::types::{BoardId, BodyFormat, PostId, TopicId, UserId};
use bw_db::error::DbError;
use bw_db::forum::{CreateTopicInput, ForumRepo};
use chrono::{DateTime, Utc};
use reqwest::redirect::Policy;
use sha2::{Digest as _, Sha256};
use sqlx::{FromRow, PgPool};
use thiserror::Error;
use url::Url;

const MAX_FEED_BYTES: usize = 2 * 1024 * 1024;
const MAX_REDIRECT_HOPS: usize = 3;

#[derive(Debug, Error)]
pub enum RssImportError {
    #[error("invalid or disallowed feed URL: {0}")]
    InvalidUrl(String),
    #[error("feed URL blocked by SSRF policy")]
    SsrfBlocked,
    #[error("too many redirects")]
    TooManyRedirects,
    #[error("feed HTTP fetch failed: {0}")]
    Fetch(String),
    #[error("feed response exceeded {MAX_FEED_BYTES} bytes")]
    ResponseTooLarge,
    #[error("database error: {0}")]
    Db(#[from] DbError),
}

#[derive(Debug, Clone, FromRow)]
pub struct RssFeedRecord {
    pub id: i64,
    pub name: String,
    pub feed_url: String,
    pub board_id: i64,
    pub author_user_id: Option<i64>,
    pub enabled: bool,
    pub poll_interval_minutes: i32,
    pub max_items_per_poll: i32,
    pub last_polled_at: Option<DateTime<Utc>>,
    pub last_status: String,
    pub last_error: String,
    pub items_imported_total: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFeedItem {
    pub guid: String,
    pub title: String,
    pub link: String,
    pub summary_html: String,
    pub published_raw: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct FeedPollOutcome {
    pub feed_id: i64,
    pub items_found: usize,
    pub items_imported: usize,
    pub items_skipped_dup: usize,
    pub created_topic_ids: Vec<i64>,
}

pub struct RssImporterPlugin {
    pub pool: PgPool,
}

impl RssImporterPlugin {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl BoardwrightPlugin for RssImporterPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            id: "rss_importer",
            name: "RSS/Atom Feed Importer",
            version: "1.0.0",
            description: "Opt-in SSRF-checked RSS/Atom feed poller that publishes deduplicated discussion topics into designated boards.",
            default_enabled: false,
        }
    }

    fn migrations(&self) -> Vec<PluginMigration> {
        vec![PluginMigration {
            version: 1,
            sql: "CREATE TABLE IF NOT EXISTS plg_rss_feeds (
                id                    BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                name                  TEXT NOT NULL,
                feed_url              TEXT NOT NULL UNIQUE,
                board_id              BIGINT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
                author_user_id        BIGINT REFERENCES users(id) ON DELETE SET NULL,
                enabled               BOOLEAN NOT NULL DEFAULT TRUE,
                poll_interval_minutes INTEGER NOT NULL DEFAULT 60 CHECK (poll_interval_minutes >= 5 AND poll_interval_minutes <= 10080),
                max_items_per_poll    INTEGER NOT NULL DEFAULT 10 CHECK (max_items_per_poll >= 1 AND max_items_per_poll <= 50),
                last_polled_at        TIMESTAMPTZ,
                last_status           TEXT NOT NULL DEFAULT 'never' CHECK (last_status IN ('never', 'ok', 'error')),
                last_error            TEXT NOT NULL DEFAULT '',
                items_imported_total  BIGINT NOT NULL DEFAULT 0,
                created_at            TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                updated_at            TIMESTAMPTZ NOT NULL DEFAULT NOW()
            );
            CREATE INDEX IF NOT EXISTS idx_plg_rss_feeds_enabled
                ON plg_rss_feeds (enabled, last_polled_at);

            CREATE TABLE IF NOT EXISTS plg_rss_items (
                id             BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                feed_id        BIGINT NOT NULL REFERENCES plg_rss_feeds(id) ON DELETE CASCADE,
                item_guid_hash BYTEA NOT NULL,
                item_guid      TEXT NOT NULL,
                item_url       TEXT NOT NULL DEFAULT '',
                topic_id       BIGINT REFERENCES topics(id) ON DELETE SET NULL,
                imported_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                UNIQUE (feed_id, item_guid_hash)
            );
            CREATE INDEX IF NOT EXISTS idx_plg_rss_items_feed
                ON plg_rss_items (feed_id, imported_at DESC);

            INSERT INTO scheduled_tasks (task_key, display_name, description, enabled, interval_seconds, next_run_at)
            VALUES (
                'rss_importer_poll',
                'Poll Opt-In RSS/Atom Feeds (PLG-001)',
                'Polls enabled RSS/Atom feed subscriptions when the rss_importer plugin is enabled.',
                TRUE,
                900,
                NOW() + INTERVAL '5 minutes'
            )
            ON CONFLICT (task_key) DO NOTHING;",
        }]
    }

    fn job_handlers(&self) -> Vec<PluginJobDef> {
        vec![PluginJobDef {
            kind: "rss_importer.poll".to_string(),
            interval_seconds: Some(900),
        }]
    }
}

/// Validates a feed URL and resolves a safe pinned `SocketAddr` (rejecting non-public IPs
/// unless `allow_loopback` is explicitly set by tests).
pub async fn resolve_and_validate_feed_url(
    raw_url: &str,
    allow_loopback: bool,
) -> Result<(Url, SocketAddr), RssImportError> {
    let parsed = Url::parse(raw_url.trim())
        .map_err(|e| RssImportError::InvalidUrl(format!("malformed URL: {e}")))?;
    let scheme = parsed.scheme();
    if !matches!(scheme, "https" | "http") {
        return Err(RssImportError::InvalidUrl(
            "only http:// and https:// feed URLs are allowed".to_string(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(RssImportError::InvalidUrl(
            "credentials in feed URLs are disallowed".to_string(),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| RssImportError::InvalidUrl("missing host".to_string()))?;
    let port = parsed.port_or_known_default().unwrap_or(443);

    if !allow_loopback
        && let Ok(ip) = host
            .trim_matches(|c| c == '[' || c == ']')
            .parse::<std::net::IpAddr>()
        && !is_publicly_routable_ip(ip)
    {
        return Err(RssImportError::SsrfBlocked);
    }

    let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| RssImportError::Fetch(format!("DNS lookup failed: {e}")))?
        .collect();
    if resolved.is_empty() {
        return Err(RssImportError::Fetch(
            "host resolved to no addresses".to_string(),
        ));
    }
    if !allow_loopback {
        for addr in &resolved {
            if !is_publicly_routable_ip(addr.ip()) {
                return Err(RssImportError::SsrfBlocked);
            }
        }
    }
    Ok((parsed, resolved[0]))
}

/// Fetches an RSS/Atom feed body with SSRF-pinned IP connections and bounded redirect hops.
pub async fn fetch_feed_xml(raw_url: &str, allow_loopback: bool) -> Result<String, RssImportError> {
    let mut current_url = raw_url.trim().to_string();
    for _hop in 0..=MAX_REDIRECT_HOPS {
        let (parsed, pinned_addr) =
            resolve_and_validate_feed_url(&current_url, allow_loopback).await?;
        let host = parsed
            .host_str()
            .ok_or_else(|| RssImportError::InvalidUrl("missing host".to_string()))?;

        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(15))
            .user_agent("Boardwright-RSS-Importer/1.0")
            .resolve(host, pinned_addr)
            .build()
            .map_err(|e| RssImportError::Fetch(e.to_string()))?;

        let mut resp = client
            .get(parsed.clone())
            .header(
                reqwest::header::ACCEPT,
                "application/rss+xml, application/atom+xml, application/xml, text/xml;q=0.9",
            )
            .send()
            .await
            .map_err(|e| RssImportError::Fetch(e.to_string()))?;

        if resp.status().is_redirection() {
            let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                return Err(RssImportError::Fetch(
                    "redirect missing Location header".to_string(),
                ));
            };
            let next = parsed
                .join(loc)
                .map_err(|e| RssImportError::InvalidUrl(e.to_string()))?;
            current_url = next.to_string();
            continue;
        }

        if !resp.status().is_success() {
            return Err(RssImportError::Fetch(format!(
                "remote server returned HTTP {}",
                resp.status().as_u16()
            )));
        }

        let mut buf = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| RssImportError::Fetch(e.to_string()))?
        {
            if buf.len() + chunk.len() > MAX_FEED_BYTES {
                return Err(RssImportError::ResponseTooLarge);
            }
            buf.extend_from_slice(&chunk);
        }
        return Ok(String::from_utf8_lossy(&buf).into_owned());
    }
    Err(RssImportError::TooManyRedirects)
}

/// Pure-Rust RSS 2.0 & Atom 1.0 feed parser (zero external XML dependencies).
#[must_use]
pub fn parse_feed_items(xml: &str, max_items: usize) -> Vec<ParsedFeedItem> {
    let mut items = Vec::new();
    let cap = max_items.clamp(1, 50);

    // Try RSS 2.0 <item>...</item> blocks first, then Atom 1.0 <entry>...</entry>.
    let rss_blocks = extract_tag_blocks(xml, "item");
    if !rss_blocks.is_empty() {
        for block in rss_blocks.into_iter().take(cap) {
            let title =
                decode_xml_text(&extract_first_tag_inner(&block, "title").unwrap_or_default())
                    .trim()
                    .to_string();
            let link = sanitize_http_url(
                decode_xml_text(&extract_first_tag_inner(&block, "link").unwrap_or_default())
                    .trim(),
            );
            let guid_raw =
                decode_xml_text(&extract_first_tag_inner(&block, "guid").unwrap_or_default())
                    .trim()
                    .to_string();
            let guid = if !guid_raw.is_empty() {
                guid_raw
            } else if !link.is_empty() {
                link.clone()
            } else {
                title.clone()
            };
            if guid.is_empty() || title.is_empty() {
                continue;
            }
            let content_encoded = extract_first_tag_inner(&block, "content:encoded");
            let desc = extract_first_tag_inner(&block, "description");
            let summary_raw = content_encoded.or(desc).unwrap_or_default();
            let summary_html = decode_xml_text(&summary_raw);
            let published_raw = extract_first_tag_inner(&block, "pubDate")
                .map(|s| decode_xml_text(&s).trim().to_string())
                .filter(|s| !s.is_empty());

            items.push(ParsedFeedItem {
                guid,
                title,
                link,
                summary_html,
                published_raw,
            });
        }
        return items;
    }

    let atom_blocks = extract_tag_blocks(xml, "entry");
    for block in atom_blocks.into_iter().take(cap) {
        let title = decode_xml_text(&extract_first_tag_inner(&block, "title").unwrap_or_default())
            .trim()
            .to_string();
        let link = sanitize_http_url(&extract_atom_link(&block).unwrap_or_default());
        let id_raw = decode_xml_text(&extract_first_tag_inner(&block, "id").unwrap_or_default())
            .trim()
            .to_string();
        let guid = if !id_raw.is_empty() {
            id_raw
        } else if !link.is_empty() {
            link.clone()
        } else {
            title.clone()
        };
        if guid.is_empty() || title.is_empty() {
            continue;
        }
        let content = extract_first_tag_inner(&block, "content");
        let summary = extract_first_tag_inner(&block, "summary");
        let summary_raw = content.or(summary).unwrap_or_default();
        let summary_html = decode_xml_text(&summary_raw);
        let published_raw = extract_first_tag_inner(&block, "published")
            .or_else(|| extract_first_tag_inner(&block, "updated"))
            .map(|s| decode_xml_text(&s).trim().to_string())
            .filter(|s| !s.is_empty());

        items.push(ParsedFeedItem {
            guid,
            title,
            link,
            summary_html,
            published_raw,
        });
    }

    items
}

fn sanitize_http_url(raw: &str) -> String {
    let trimmed = raw.trim();
    match Url::parse(trimmed) {
        Ok(u) if matches!(u.scheme(), "https" | "http") => u.to_string(),
        _ => String::new(),
    }
}

fn extract_tag_blocks(xml: &str, tag: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = xml.to_ascii_lowercase();
    let open_prefix = format!("<{}", tag.to_ascii_lowercase());
    let close_pat = format!("</{}>", tag.to_ascii_lowercase());
    let mut pos = 0usize;

    while let Some(rel) = lower[pos..].find(&open_prefix) {
        let start = pos + rel;
        let after_name = start + open_prefix.len();
        let next_ch = lower.as_bytes().get(after_name).copied();
        if !matches!(next_ch, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n')) {
            pos = after_name;
            continue;
        }
        let Some(gt_rel) = lower[after_name..].find('>') else {
            break;
        };
        let inner_start = after_name + gt_rel + 1;
        let Some(end_rel) = lower[inner_start..].find(&close_pat) else {
            break;
        };
        let inner_end = inner_start + end_rel;
        out.push(xml[inner_start..inner_end].to_string());
        pos = inner_end + close_pat.len();
    }
    out
}

fn extract_first_tag_inner(block: &str, tag: &str) -> Option<String> {
    extract_tag_blocks(block, tag).into_iter().next()
}

fn extract_atom_link(block: &str) -> Option<String> {
    let lower = block.to_ascii_lowercase();
    let mut pos = 0usize;
    let mut fallback: Option<String> = None;
    while let Some(rel) = lower[pos..].find("<link") {
        let start = pos + rel;
        let after = start + 5;
        let next_ch = lower.as_bytes().get(after).copied();
        if !matches!(next_ch, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')) {
            pos = after;
            continue;
        }
        let Some(gt_rel) = lower[after..].find('>') else {
            break;
        };
        let tag_raw = &block[start..after + gt_rel + 1];
        if let Some(href) = extract_xml_attr(tag_raw, "href") {
            let rel_attr =
                extract_xml_attr(tag_raw, "rel").unwrap_or_else(|| "alternate".to_string());
            let decoded = decode_xml_entities(&href);
            if rel_attr.eq_ignore_ascii_case("alternate") {
                return Some(decoded);
            }
            if fallback.is_none() {
                fallback = Some(decoded);
            }
        }
        pos = after + gt_rel + 1;
    }
    fallback
}

fn extract_xml_attr(tag: &str, attr: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    for quote in ['"', '\''] {
        let needle = format!("{attr}={quote}");
        if let Some(idx) = lower.find(&needle) {
            let val_start = idx + needle.len();
            if let Some(end_rel) = tag[val_start..].find(quote) {
                return Some(tag[val_start..val_start + end_rel].to_string());
            }
        }
    }
    None
}

fn decode_xml_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("<![CDATA[")
        && let Some(inner) = rest.strip_suffix("]]>")
    {
        return inner.to_string();
    }
    decode_xml_entities(trimmed)
}

fn decode_xml_entities(raw: &str) -> String {
    raw.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Computes a deterministic SHA-256 hash of the item's GUID (or URL fallback) for deduplication.
#[must_use]
pub fn item_guid_hash(guid: &str) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(guid.trim().as_bytes());
    h.finalize().to_vec()
}

/// Sanitizes an imported RSS/Atom item into safe rendered HTML + plain Markdown fallback body.
#[must_use]
pub fn format_imported_item_bodies(feed_name: &str, item: &ParsedFeedItem) -> (String, String) {
    let clean_summary_html = sanitize_html(&item.summary_html);
    let source_link_html = if !item.link.is_empty() {
        format!(
            "<p class=\"bw-rss-source\">Imported from <strong>{}</strong> &middot; <a href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">Read original article</a></p>",
            html_escape_simple(feed_name),
            html_escape_simple(&item.link),
        )
    } else {
        format!(
            "<p class=\"bw-rss-source\">Imported from <strong>{}</strong></p>",
            html_escape_simple(feed_name),
        )
    };
    let rendered_html = sanitize_html(&format!("{clean_summary_html}\n{source_link_html}"));

    let plain_excerpt = strip_tags_for_markdown(&clean_summary_html);
    let mut body_raw = String::new();
    if !plain_excerpt.is_empty() {
        body_raw.push_str(&plain_excerpt);
        body_raw.push_str("\n\n");
    }
    if !item.link.is_empty() {
        body_raw.push_str(&format!(
            "Imported from **{feed_name}** — [Read original article]({})",
            item.link
        ));
    } else {
        body_raw.push_str(&format!("Imported from **{feed_name}**"));
    }

    (body_raw, rendered_html)
}

fn html_escape_simple(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn strip_tags_for_markdown(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn slugify_title(title: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 80 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "feed-item".to_string()
    } else {
        trimmed
    }
}

pub struct RssImporterRepo;

impl RssImporterRepo {
    pub async fn list_feeds(pool: &PgPool) -> Result<Vec<RssFeedRecord>, DbError> {
        let rows = sqlx::query_as::<_, RssFeedRecord>(
            "SELECT id, name, feed_url, board_id, author_user_id, enabled,
                    poll_interval_minutes, max_items_per_poll, last_polled_at,
                    last_status, last_error, items_imported_total, created_at, updated_at
             FROM plg_rss_feeds
             ORDER BY id ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_feed(pool: &PgPool, id: i64) -> Result<Option<RssFeedRecord>, DbError> {
        let row = sqlx::query_as::<_, RssFeedRecord>(
            "SELECT id, name, feed_url, board_id, author_user_id, enabled,
                    poll_interval_minutes, max_items_per_poll, last_polled_at,
                    last_status, last_error, items_imported_total, created_at, updated_at
             FROM plg_rss_feeds
             WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    pub async fn create_feed(
        pool: &PgPool,
        name: &str,
        feed_url: &str,
        board_id: BoardId,
        author_user_id: Option<UserId>,
        poll_interval_minutes: i32,
        max_items_per_poll: i32,
    ) -> Result<RssFeedRecord, DbError> {
        let row = sqlx::query_as::<_, RssFeedRecord>(
            "INSERT INTO plg_rss_feeds (
                name, feed_url, board_id, author_user_id, poll_interval_minutes, max_items_per_poll
             )
             VALUES ($1, $2, $3, $4, $5, $6)
             RETURNING id, name, feed_url, board_id, author_user_id, enabled,
                       poll_interval_minutes, max_items_per_poll, last_polled_at,
                       last_status, last_error, items_imported_total, created_at, updated_at",
        )
        .bind(name.trim())
        .bind(feed_url.trim())
        .bind(board_id.0)
        .bind(author_user_id.map(|u| u.0))
        .bind(poll_interval_minutes.clamp(5, 10080))
        .bind(max_items_per_poll.clamp(1, 50))
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    pub async fn toggle_feed(pool: &PgPool, id: i64) -> Result<bool, DbError> {
        let next: Option<bool> = sqlx::query_scalar(
            "UPDATE plg_rss_feeds
             SET enabled = NOT enabled, updated_at = NOW()
             WHERE id = $1
             RETURNING enabled",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(next.unwrap_or(false))
    }

    pub async fn delete_feed(pool: &PgPool, id: i64) -> Result<u64, DbError> {
        let res = sqlx::query("DELETE FROM plg_rss_feeds WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected())
    }

    pub async fn list_due_feeds(pool: &PgPool) -> Result<Vec<RssFeedRecord>, DbError> {
        let rows = sqlx::query_as::<_, RssFeedRecord>(
            "SELECT id, name, feed_url, board_id, author_user_id, enabled,
                    poll_interval_minutes, max_items_per_poll, last_polled_at,
                    last_status, last_error, items_imported_total, created_at, updated_at
             FROM plg_rss_feeds
             WHERE enabled = TRUE
               AND (
                   last_polled_at IS NULL
                   OR last_polled_at + make_interval(mins => poll_interval_minutes) <= NOW()
               )
             ORDER BY last_polled_at ASC NULLS FIRST, id ASC
             LIMIT 25",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn record_poll_result(
        pool: &PgPool,
        feed_id: i64,
        imported_delta: i64,
        status: &str,
        error_msg: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE plg_rss_feeds
             SET last_polled_at = NOW(),
                 last_status = $2,
                 last_error = $3,
                 items_imported_total = items_imported_total + $4,
                 updated_at = NOW()
             WHERE id = $1",
        )
        .bind(feed_id)
        .bind(status)
        .bind(error_msg.chars().take(500).collect::<String>())
        .bind(imported_delta.max(0))
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Resolves the posting user for a feed (configured author, else first active admin).
    async fn resolve_feed_author(
        pool: &PgPool,
        preferred: Option<i64>,
    ) -> Result<Option<(UserId, String)>, DbError> {
        if let Some(uid) = preferred
            && let Some((id, name)) = sqlx::query_as::<_, (i64, String)>(
                "SELECT id, display_name FROM users WHERE id = $1 AND status = 'active'",
            )
            .bind(uid)
            .fetch_optional(pool)
            .await?
        {
            return Ok(Some((UserId(id), name)));
        }
        let fallback = sqlx::query_as::<_, (i64, String)>(
            "SELECT id, display_name FROM users WHERE status = 'active' ORDER BY (primary_group_id = 1) DESC, id ASC LIMIT 1",
        )
        .fetch_optional(pool)
        .await?;
        Ok(fallback.map(|(id, name)| (UserId(id), name)))
    }

    /// Imports parsed feed items into `feed.board_id` with atomic GUID/URL deduplication.
    pub async fn import_items_for_feed(
        pool: &PgPool,
        feed: &RssFeedRecord,
        items: &[ParsedFeedItem],
        ts_config: &str,
    ) -> Result<FeedPollOutcome, RssImportError> {
        let mut outcome = FeedPollOutcome {
            feed_id: feed.id,
            items_found: items.len(),
            ..Default::default()
        };

        let Some((author_id, author_name)) =
            Self::resolve_feed_author(pool, feed.author_user_id).await?
        else {
            return Err(RssImportError::Fetch(
                "no active author user available for feed import".to_string(),
            ));
        };

        for item in items
            .iter()
            .take(usize::try_from(feed.max_items_per_poll.max(1)).unwrap_or(10))
        {
            let hash = item_guid_hash(&item.guid);
            let inserted_id: Option<i64> = sqlx::query_scalar(
                "INSERT INTO plg_rss_items (feed_id, item_guid_hash, item_guid, item_url)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (feed_id, item_guid_hash) DO NOTHING
                 RETURNING id",
            )
            .bind(feed.id)
            .bind(&hash)
            .bind(item.guid.chars().take(512).collect::<String>())
            .bind(item.link.chars().take(1024).collect::<String>())
            .fetch_optional(pool)
            .await
            .map_err(DbError::from)?;

            let Some(item_row_id) = inserted_id else {
                outcome.items_skipped_dup += 1;
                continue;
            };

            let title: String = item.title.trim().chars().take(200).collect();
            let slug = slugify_title(&title);
            let (body_raw, body_html) = format_imported_item_bodies(&feed.name, item);

            match ForumRepo::create_topic(
                pool,
                CreateTopicInput {
                    board_id: BoardId(feed.board_id),
                    prefix_id: None,
                    author_id,
                    author_name_snapshot: author_name.clone(),
                    title,
                    slug,
                    body_raw,
                    body_format: BodyFormat::Markdown,
                    is_approved: true,
                    ip_addr: None,
                    ts_config: ts_config.to_string(),
                },
            )
            .await
            {
                Ok((topic, first_post)) => {
                    let _ = sqlx::query("UPDATE posts SET body_html_cache = $2 WHERE id = $1")
                        .bind(PostId(first_post.id).0)
                        .bind(&body_html)
                        .execute(pool)
                        .await;
                    let _ = sqlx::query("UPDATE plg_rss_items SET topic_id = $2 WHERE id = $1")
                        .bind(item_row_id)
                        .bind(TopicId(topic.id).0)
                        .execute(pool)
                        .await;
                    outcome.items_imported += 1;
                    outcome.created_topic_ids.push(topic.id);
                }
                Err(err) => {
                    // Roll back the dedup marker if topic creation failed so it can retry later.
                    let _ = sqlx::query("DELETE FROM plg_rss_items WHERE id = $1")
                        .bind(item_row_id)
                        .execute(pool)
                        .await;
                    return Err(RssImportError::Db(err));
                }
            }
        }

        Self::record_poll_result(
            pool,
            feed.id,
            i64::try_from(outcome.items_imported).unwrap_or(0),
            "ok",
            "",
        )
        .await?;

        Ok(outcome)
    }

    /// Fetches and imports a single feed end-to-end.
    pub async fn poll_single_feed(
        pool: &PgPool,
        feed: &RssFeedRecord,
        ts_config: &str,
        allow_loopback: bool,
    ) -> Result<FeedPollOutcome, RssImportError> {
        match fetch_feed_xml(&feed.feed_url, allow_loopback).await {
            Ok(xml) => {
                let max = usize::try_from(feed.max_items_per_poll.max(1)).unwrap_or(10);
                let items = parse_feed_items(&xml, max);
                match Self::import_items_for_feed(pool, feed, &items, ts_config).await {
                    Ok(out) => Ok(out),
                    Err(e) => {
                        let _ = Self::record_poll_result(pool, feed.id, 0, "error", &e.to_string())
                            .await;
                        Err(e)
                    }
                }
            }
            Err(e) => {
                let _ = Self::record_poll_result(pool, feed.id, 0, "error", &e.to_string()).await;
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rss_2_0_with_cdata_and_sanitizes_xss() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/">
          <channel>
            <title>Release Feed</title>
            <item>
              <title>Boardwright v2.0 Released</title>
              <link>https://example.com/releases/v2</link>
              <guid>urn:release:v2</guid>
              <description><![CDATA[<p>Big release!</p><script>alert(1)</script><img src="javascript:alert(2)">]]></description>
            </item>
            <item>
              <title>Bad Scheme Link</title>
              <link>javascript:alert(3)</link>
              <guid>urn:release:bad</guid>
              <description>Plain summary</description>
            </item>
          </channel>
        </rss>"#;

        let items = parse_feed_items(xml, 10);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].guid, "urn:release:v2");
        assert_eq!(items[0].title, "Boardwright v2.0 Released");
        assert_eq!(items[0].link, "https://example.com/releases/v2");

        let (_raw, html) = format_imported_item_bodies("Release Feed", &items[0]);
        assert!(html.contains("Big release!"));
        assert!(!html.contains("<script>"));
        assert!(!html.contains("javascript:"));

        // Disallowed scheme in <link> is stripped cleanly
        assert_eq!(items[1].link, "");
    }

    #[test]
    fn parses_atom_1_0_entries() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
        <feed xmlns="http://www.w3.org/2005/Atom">
          <title>Dev Blog</title>
          <entry>
            <id>tag:example.com,2026:post-42</id>
            <title>Rust &amp; Postgres Notes</title>
            <link rel="self" href="https://example.com/feed.xml" />
            <link rel="alternate" href="https://example.com/posts/42" />
            <summary>Clean summary &lt;b&gt;bold&lt;/b&gt;</summary>
          </entry>
        </feed>"#;

        let items = parse_feed_items(xml, 10);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].guid, "tag:example.com,2026:post-42");
        assert_eq!(items[0].title, "Rust & Postgres Notes");
        assert_eq!(items[0].link, "https://example.com/posts/42");
        assert!(items[0].summary_html.contains("<b>bold</b>"));
    }

    #[tokio::test]
    async fn ssrf_blocks_loopback_and_private_feed_urls() {
        let err = resolve_and_validate_feed_url("http://127.0.0.1:8080/feed.xml", false)
            .await
            .expect_err("loopback must be blocked");
        assert!(matches!(err, RssImportError::SsrfBlocked));

        let err2 = resolve_and_validate_feed_url("http://169.254.169.254/latest/meta-data", false)
            .await
            .expect_err("link-local metadata must be blocked");
        assert!(matches!(err2, RssImportError::SsrfBlocked));

        let err3 = resolve_and_validate_feed_url("file:///etc/passwd", false)
            .await
            .expect_err("file scheme must be rejected");
        assert!(matches!(err3, RssImportError::InvalidUrl(_)));
    }
}
