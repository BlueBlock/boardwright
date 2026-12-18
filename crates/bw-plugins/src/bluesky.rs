//! First-party `bw-bluesky-crosspost` plugin (`PLG-002`):
//! Opt-in outbound syndication of newly published public topics to an admin-configured
//! Bluesky / ATProto account.
//!
//! Hard security & privacy invariants:
//! - Disabled by default (`default_enabled = false`).
//! - App password encrypted at rest via `SecretKeyring` (never rendered in plaintext).
//! - Strictly blocked in Private Forum Mode (`allow_guest_access == false`).
//! - Strictly blocked for private/restricted boards (only guest-viewable boards allowed).
//! - SSRF-pinned HTTPS client to the configured PDS host.

use std::net::SocketAddr;
use std::time::Duration;

use async_trait::async_trait;
use bw_core::crypto::SecretKeyring;
use bw_core::plugin::{BoardwrightPlugin, PluginJobDef, PluginMetadata, PluginMigration};
use bw_core::ssrf::is_publicly_routable_ip;
use bw_core::types::{BoardId, TopicId};
use bw_db::error::DbError;
use chrono::{DateTime, Utc};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use thiserror::Error;
use url::Url;

pub const BLUESKY_SECRET_AAD: &[u8] = b"bw:plg:bluesky:app_password:v1";

#[derive(Debug, Error)]
pub enum BlueskyError {
    #[error("invalid PDS URL: {0}")]
    InvalidUrl(String),
    #[error("PDS endpoint blocked by SSRF policy")]
    SsrfBlocked,
    #[error("Bluesky cross-posting is blocked by privacy policy: {0}")]
    PrivacyBlocked(String),
    #[error("Bluesky credentials are not configured")]
    NotConfigured,
    #[error("credential encryption/decryption error: {0}")]
    Crypto(String),
    #[error("ATProto HTTP error: {0}")]
    Http(String),
    #[error("database error: {0}")]
    Db(#[from] DbError),
}

#[derive(Debug, Clone, FromRow)]
pub struct BlueskyConfigRecord {
    pub id: i32,
    pub pds_url: String,
    pub handle: String,
    pub app_password_enc: Vec<u8>,
    pub enabled_board_ids: Vec<i64>,
    pub include_excerpt: bool,
    pub max_excerpt_chars: i32,
    pub updated_at: DateTime<Utc>,
}

impl Default for BlueskyConfigRecord {
    fn default() -> Self {
        Self {
            id: 1,
            pds_url: "https://bsky.social".to_string(),
            handle: String::new(),
            app_password_enc: Vec::new(),
            enabled_board_ids: Vec::new(),
            include_excerpt: true,
            max_excerpt_chars: 180,
            updated_at: Utc::now(),
        }
    }
}

impl BlueskyConfigRecord {
    #[must_use]
    pub fn has_password(&self) -> bool {
        !self.app_password_enc.is_empty()
    }

    #[must_use]
    pub fn is_board_enabled(&self, board_id: BoardId) -> bool {
        self.enabled_board_ids.contains(&board_id.0)
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct BlueskyDeliveryRecord {
    pub id: i64,
    pub topic_id: i64,
    pub board_id: i64,
    pub status: String,
    pub at_uri: String,
    pub error_message: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlueskyPostPayload {
    pub text: String,
    pub link_byte_start: usize,
    pub link_byte_end: usize,
    pub canonical_url: String,
}

pub struct BlueskyCrosspostPlugin {
    pub pool: PgPool,
}

impl BlueskyCrosspostPlugin {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl BoardwrightPlugin for BlueskyCrosspostPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            id: "bluesky_crosspost",
            name: "Bluesky / ATProto Cross-Poster",
            version: "1.0.0",
            description: "Opt-in outbound syndication of new public topics to Bluesky/ATProto (encrypted credentials, hard-blocked on private boards and Private Forum Mode).",
            default_enabled: false,
        }
    }

    fn migrations(&self) -> Vec<PluginMigration> {
        vec![PluginMigration {
            version: 1,
            sql: "CREATE TABLE IF NOT EXISTS plg_bluesky_config (
                id                INTEGER PRIMARY KEY CHECK (id = 1),
                pds_url           TEXT NOT NULL DEFAULT 'https://bsky.social',
                handle            TEXT NOT NULL DEFAULT '',
                app_password_enc  BYTEA NOT NULL DEFAULT '\\x',
                enabled_board_ids BIGINT[] NOT NULL DEFAULT '{}',
                include_excerpt   BOOLEAN NOT NULL DEFAULT TRUE,
                max_excerpt_chars INTEGER NOT NULL DEFAULT 180 CHECK (max_excerpt_chars >= 40 AND max_excerpt_chars <= 240),
                updated_at        TIMESTAMPTZ NOT NULL DEFAULT NOW()
            );
            INSERT INTO plg_bluesky_config (id) VALUES (1) ON CONFLICT (id) DO NOTHING;

            CREATE TABLE IF NOT EXISTS plg_bluesky_deliveries (
                id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                topic_id      BIGINT NOT NULL UNIQUE REFERENCES topics(id) ON DELETE CASCADE,
                board_id      BIGINT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
                status        TEXT NOT NULL CHECK (status IN ('queued', 'sent', 'skipped', 'failed')),
                at_uri        TEXT NOT NULL DEFAULT '',
                error_message TEXT NOT NULL DEFAULT '',
                created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
            );
            CREATE INDEX IF NOT EXISTS idx_plg_bluesky_deliveries_created
                ON plg_bluesky_deliveries (created_at DESC);",
        }]
    }

    fn job_handlers(&self) -> Vec<PluginJobDef> {
        vec![PluginJobDef {
            kind: "bluesky.crosspost".to_string(),
            interval_seconds: None,
        }]
    }
}

/// Validates a PDS base URL and resolves a safe pinned `SocketAddr`.
pub async fn resolve_and_validate_pds_url(
    raw_url: &str,
    allow_loopback: bool,
) -> Result<(Url, SocketAddr), BlueskyError> {
    let parsed = Url::parse(raw_url.trim().trim_end_matches('/'))
        .map_err(|e| BlueskyError::InvalidUrl(e.to_string()))?;
    if !allow_loopback && parsed.scheme() != "https" {
        return Err(BlueskyError::InvalidUrl(
            "PDS URL must use https://".to_string(),
        ));
    }
    if allow_loopback && !matches!(parsed.scheme(), "https" | "http") {
        return Err(BlueskyError::InvalidUrl(
            "PDS URL must use http:// or https://".to_string(),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| BlueskyError::InvalidUrl("PDS URL missing host".to_string()))?;
    let port = parsed.port_or_known_default().unwrap_or(443);

    if !allow_loopback
        && let Ok(ip) = host
            .trim_matches(|c| c == '[' || c == ']')
            .parse::<std::net::IpAddr>()
        && !is_publicly_routable_ip(ip)
    {
        return Err(BlueskyError::SsrfBlocked);
    }

    let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| BlueskyError::Http(format!("PDS DNS lookup failed: {e}")))?
        .collect();
    if resolved.is_empty() {
        return Err(BlueskyError::Http(
            "PDS host resolved to no addresses".to_string(),
        ));
    }
    if !allow_loopback {
        for addr in &resolved {
            if !is_publicly_routable_ip(addr.ip()) {
                return Err(BlueskyError::SsrfBlocked);
            }
        }
    }
    Ok((parsed, resolved[0]))
}

/// Formats a Bluesky post payload (<= 300 characters) with exact UTF-8 byte offsets for the link facet.
#[must_use]
pub fn build_bluesky_post_payload(
    title: &str,
    excerpt_raw: &str,
    canonical_url: &str,
    include_excerpt: bool,
    max_excerpt_chars: usize,
) -> BlueskyPostPayload {
    const MAX_BSKY_CHARS: usize = 300;
    let url = canonical_url.trim().to_string();
    let clean_title: String = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let clean_excerpt: String = excerpt_raw.split_whitespace().collect::<Vec<_>>().join(" ");

    let url_chars = url.chars().count();
    let budget_before_url = MAX_BSKY_CHARS.saturating_sub(url_chars + 2);

    let mut body = String::new();
    let title_budget = budget_before_url.min(140);
    body.push_str(&truncate_chars(&clean_title, title_budget));

    if include_excerpt && !clean_excerpt.is_empty() {
        let remaining = budget_before_url.saturating_sub(body.chars().count() + 2);
        let excerpt_budget = remaining.min(max_excerpt_chars.clamp(40, 240));
        if excerpt_budget >= 20 {
            body.push_str("\n\n");
            body.push_str(&truncate_chars(&clean_excerpt, excerpt_budget));
        }
    }

    if !body.is_empty() {
        body.push_str("\n\n");
    }
    let link_byte_start = body.len();
    body.push_str(&url);
    let link_byte_end = body.len();

    BlueskyPostPayload {
        text: body,
        link_byte_start,
        link_byte_end,
        canonical_url: url,
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars <= 3 {
        return s.chars().take(max_chars).collect();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[derive(Debug, Deserialize)]
struct CreateSessionResponse {
    did: String,
    #[serde(rename = "accessJwt")]
    access_jwt: String,
}

#[derive(Debug, Deserialize)]
struct CreateRecordResponse {
    uri: String,
}

/// Publishes a single post to the configured Bluesky/ATProto PDS using `createSession` + `createRecord`.
pub async fn publish_to_atproto(
    pds_url: &str,
    handle: &str,
    app_password: &str,
    payload: &BlueskyPostPayload,
    allow_loopback: bool,
) -> Result<String, BlueskyError> {
    let (base_url, pinned_addr) = resolve_and_validate_pds_url(pds_url, allow_loopback).await?;
    let host = base_url
        .host_str()
        .ok_or_else(|| BlueskyError::InvalidUrl("missing host".to_string()))?;

    let client = reqwest::Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(15))
        .user_agent("Boardwright-Bluesky-Crosspost/1.0")
        .resolve(host, pinned_addr)
        .build()
        .map_err(|e| BlueskyError::Http(e.to_string()))?;

    let base_str = base_url.as_str().trim_end_matches('/');
    let session_url = format!("{base_str}/xrpc/com.atproto.server.createSession");
    let session_body = serde_json::to_vec(&serde_json::json!({
        "identifier": handle.trim(),
        "password": app_password,
    }))
    .map_err(|e| BlueskyError::Http(e.to_string()))?;

    let sess_resp = client
        .post(&session_url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(session_body)
        .send()
        .await
        .map_err(|e| BlueskyError::Http(format!("createSession request failed: {e}")))?;
    if !sess_resp.status().is_success() {
        return Err(BlueskyError::Http(format!(
            "createSession returned HTTP {}",
            sess_resp.status().as_u16()
        )));
    }
    let sess_bytes = sess_resp
        .bytes()
        .await
        .map_err(|e| BlueskyError::Http(e.to_string()))?;
    let session: CreateSessionResponse = serde_json::from_slice(&sess_bytes)
        .map_err(|e| BlueskyError::Http(format!("invalid createSession JSON: {e}")))?;

    let record_url = format!("{base_str}/xrpc/com.atproto.repo.createRecord");
    let record_body = serde_json::to_vec(&serde_json::json!({
        "repo": session.did,
        "collection": "app.bsky.feed.post",
        "record": {
            "$type": "app.bsky.feed.post",
            "text": payload.text,
            "createdAt": Utc::now().to_rfc3339(),
            "facets": [
                {
                    "index": {
                        "byteStart": payload.link_byte_start,
                        "byteEnd": payload.link_byte_end
                    },
                    "features": [
                        {
                            "$type": "app.bsky.richtext.facet#link",
                            "uri": payload.canonical_url
                        }
                    ]
                }
            ]
        }
    }))
    .map_err(|e| BlueskyError::Http(e.to_string()))?;

    let rec_resp = client
        .post(&record_url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", session.access_jwt),
        )
        .body(record_body)
        .send()
        .await
        .map_err(|e| BlueskyError::Http(format!("createRecord request failed: {e}")))?;
    if !rec_resp.status().is_success() {
        return Err(BlueskyError::Http(format!(
            "createRecord returned HTTP {}",
            rec_resp.status().as_u16()
        )));
    }
    let rec_bytes = rec_resp
        .bytes()
        .await
        .map_err(|e| BlueskyError::Http(e.to_string()))?;
    let created: CreateRecordResponse = serde_json::from_slice(&rec_bytes)
        .map_err(|e| BlueskyError::Http(format!("invalid createRecord JSON: {e}")))?;
    Ok(created.uri)
}

pub struct BlueskyRepo;

#[derive(Debug, Clone)]
pub struct SaveBlueskyConfigInput<'a> {
    pub pds_url: &'a str,
    pub handle: &'a str,
    pub new_app_password: Option<&'a str>,
    pub clear_password: bool,
    pub enabled_board_ids: &'a [i64],
    pub include_excerpt: bool,
    pub max_excerpt_chars: i32,
}

impl BlueskyRepo {
    pub async fn load_config(pool: &PgPool) -> Result<BlueskyConfigRecord, DbError> {
        let row = sqlx::query_as::<_, BlueskyConfigRecord>(
            "SELECT id, pds_url, handle, app_password_enc, enabled_board_ids,
                    include_excerpt, max_excerpt_chars, updated_at
             FROM plg_bluesky_config
             WHERE id = 1",
        )
        .fetch_optional(pool)
        .await?;
        Ok(row.unwrap_or_default())
    }

    pub async fn save_config(
        pool: &PgPool,
        keyring: &SecretKeyring,
        input: SaveBlueskyConfigInput<'_>,
    ) -> Result<BlueskyConfigRecord, BlueskyError> {
        let existing = Self::load_config(pool).await?;
        let enc_bytes = if input.clear_password {
            Vec::new()
        } else if let Some(pw) = input
            .new_app_password
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            keyring
                .encrypt(BLUESKY_SECRET_AAD, pw.as_bytes())
                .map_err(|e| BlueskyError::Crypto(e.to_string()))?
        } else {
            existing.app_password_enc
        };

        let row = sqlx::query_as::<_, BlueskyConfigRecord>(
            "INSERT INTO plg_bluesky_config (
                id, pds_url, handle, app_password_enc, enabled_board_ids,
                include_excerpt, max_excerpt_chars, updated_at
             )
             VALUES (1, $1, $2, $3, $4, $5, $6, NOW())
             ON CONFLICT (id) DO UPDATE SET
                pds_url = EXCLUDED.pds_url,
                handle = EXCLUDED.handle,
                app_password_enc = EXCLUDED.app_password_enc,
                enabled_board_ids = EXCLUDED.enabled_board_ids,
                include_excerpt = EXCLUDED.include_excerpt,
                max_excerpt_chars = EXCLUDED.max_excerpt_chars,
                updated_at = NOW()
             RETURNING id, pds_url, handle, app_password_enc, enabled_board_ids,
                       include_excerpt, max_excerpt_chars, updated_at",
        )
        .bind(input.pds_url.trim().trim_end_matches('/'))
        .bind(input.handle.trim())
        .bind(&enc_bytes)
        .bind(input.enabled_board_ids)
        .bind(input.include_excerpt)
        .bind(input.max_excerpt_chars.clamp(40, 240))
        .fetch_one(pool)
        .await
        .map_err(DbError::from)?;
        Ok(row)
    }

    pub fn decrypt_app_password(
        keyring: &SecretKeyring,
        cfg: &BlueskyConfigRecord,
    ) -> Result<String, BlueskyError> {
        if cfg.app_password_enc.is_empty() {
            return Err(BlueskyError::NotConfigured);
        }
        let plain = keyring
            .decrypt(BLUESKY_SECRET_AAD, &cfg.app_password_enc)
            .map_err(|e| BlueskyError::Crypto(e.to_string()))?;
        String::from_utf8(plain).map_err(|e| BlueskyError::Crypto(e.to_string()))
    }

    pub async fn record_delivery(
        pool: &PgPool,
        topic_id: TopicId,
        board_id: BoardId,
        status: &str,
        at_uri: &str,
        error_message: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO plg_bluesky_deliveries (topic_id, board_id, status, at_uri, error_message)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (topic_id) DO UPDATE SET
                status = EXCLUDED.status,
                at_uri = EXCLUDED.at_uri,
                error_message = EXCLUDED.error_message",
        )
        .bind(topic_id.0)
        .bind(board_id.0)
        .bind(status)
        .bind(at_uri.chars().take(512).collect::<String>())
        .bind(error_message.chars().take(500).collect::<String>())
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn list_recent_deliveries(
        pool: &PgPool,
        limit: i64,
    ) -> Result<Vec<BlueskyDeliveryRecord>, DbError> {
        let rows = sqlx::query_as::<_, BlueskyDeliveryRecord>(
            "SELECT id, topic_id, board_id, status, at_uri, error_message, created_at
             FROM plg_bluesky_deliveries
             ORDER BY created_at DESC, id DESC
             LIMIT $1",
        )
        .bind(limit.clamp(1, 100))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_core::crypto::SecretCipherSuite;

    #[test]
    fn payload_builder_stays_within_300_chars_and_computes_exact_utf8_facet_bytes() {
        let title = "Hello 世界 — Boardwright Release";
        let excerpt = "This is a long excerpt ".repeat(20);
        let url = "https://forum.example.com/topics/42-hello";
        let payload = build_bluesky_post_payload(title, &excerpt, url, true, 180);
        assert!(payload.text.chars().count() <= 300);
        assert_eq!(
            &payload.text[payload.link_byte_start..payload.link_byte_end],
            url
        );
    }

    #[test]
    fn secret_keyring_roundtrips_app_password_with_aad() {
        let keyring = SecretKeyring::single([0x42u8; 32], SecretCipherSuite::default());
        let ct = keyring
            .encrypt(BLUESKY_SECRET_AAD, b"abcd-efgh-ijkl-mnop")
            .expect("encrypt");
        assert_ne!(ct, b"abcd-efgh-ijkl-mnop");
        let cfg = BlueskyConfigRecord {
            app_password_enc: ct,
            ..Default::default()
        };
        let pt = BlueskyRepo::decrypt_app_password(&keyring, &cfg).expect("decrypt");
        assert_eq!(pt, "abcd-efgh-ijkl-mnop");
    }

    #[tokio::test]
    async fn pds_url_rejects_http_and_ssrf_when_loopback_disallowed() {
        let err = resolve_and_validate_pds_url("http://bsky.social", false)
            .await
            .expect_err("non-https must fail");
        assert!(matches!(err, BlueskyError::InvalidUrl(_)));

        let err2 = resolve_and_validate_pds_url("https://127.0.0.1:443", false)
            .await
            .expect_err("loopback must fail SSRF");
        assert!(matches!(err2, BlueskyError::SsrfBlocked));
    }
}
