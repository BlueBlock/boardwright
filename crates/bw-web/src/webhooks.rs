//! Outgoing signed webhook envelope generation, HMAC-SHA256 signing, SSRF validation,
//! and asynchronous delivery via PostgreSQL `jobs`.

use std::net::SocketAddr;
use std::time::Duration;

use bw_core::ssrf::is_publicly_routable_ip;
use bw_db::jobs::JobsRepo;
use bw_db::settings::SettingsRepo;
use bw_db::webhooks::{
    WebhookRepo, decrypt_webhook_secret_with_keyring, encrypt_webhook_secret_with_keyring,
};
use chrono::Utc;
use hmac::{Hmac, Mac};
use reqwest::redirect::Policy;
use serde::Serialize;
use serde_json::Value;
use sha2::{Sha256, Sha512};
use url::Url;
use uuid::Uuid;

use crate::state::AppState;

pub const WEBHOOK_RETRY_DELAYS_SECS: &[i64] = &[30, 120, 600, 1800, 3600];

pub const SUPPORTED_WEBHOOK_EVENTS: &[&str] = &[
    "post.created",
    "post.deleted",
    "topic.created",
    "topic.moved",
    "user.registered",
    "report.created",
    "warning.issued",
    "ban.created",
    "security.login_spray",
    "security.plugin_tampered",
    "webhook.ping",
];

#[derive(Debug, Serialize)]
pub struct WebhookEnvelope {
    pub id: String,
    pub event: String,
    pub occurred_at: String,
    pub forum: WebhookForumInfo,
    pub data: Value,
}

#[derive(Debug, Serialize)]
pub struct WebhookForumInfo {
    pub name: String,
    pub url: String,
}

/// Computes `sha256=<lowercase_hex(HMAC_SHA256(secret, "{timestamp}.{raw_body}"))>`.
#[must_use]
pub fn sign_webhook_payload(secret: &[u8], timestamp: i64, raw_body: &[u8]) -> String {
    type HmacSha256 = Hmac<Sha256>;
    match <HmacSha256 as Mac>::new_from_slice(secret) {
        Ok(mut mac) => {
            mac.update(format!("{timestamp}.").as_bytes());
            mac.update(raw_body);
            format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
        }
        Err(_) => "sha256=invalid".to_string(),
    }
}

/// Computes `sha512=<lowercase_hex(HMAC_SHA512(secret, "{timestamp}.{raw_body}"))>`
/// for dual-hash cryptographic agility (`x-boardwright-signature-512`).
#[must_use]
pub fn sign_webhook_payload_512(secret: &[u8], timestamp: i64, raw_body: &[u8]) -> String {
    type HmacSha512 = Hmac<Sha512>;
    match <HmacSha512 as Mac>::new_from_slice(secret) {
        Ok(mut mac) => {
            mac.update(format!("{timestamp}.").as_bytes());
            mac.update(raw_body);
            format!("sha512={}", hex::encode(mac.finalize().into_bytes()))
        }
        Err(_) => "sha512=invalid".to_string(),
    }
}

/// Enqueues `webhook.deliver` jobs for every active webhook subscribed to `event_kind`.
pub async fn enqueue_domain_event(state: &AppState, event_kind: &str, data: Value) {
    let Ok(hooks) = WebhookRepo::list_matching_active(&state.pool, event_kind).await else {
        return;
    };
    if hooks.is_empty() {
        return;
    }
    let site_name = SettingsRepo::get_raw(&state.pool, "site.name")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "Boardwright Forum".to_string());

    for hook in hooks {
        let delivery_id = Uuid::new_v4().to_string();
        let envelope = WebhookEnvelope {
            id: delivery_id.clone(),
            event: event_kind.to_string(),
            occurred_at: Utc::now().to_rfc3339(),
            forum: WebhookForumInfo {
                name: site_name.clone(),
                url: state.urls.public_url.clone(),
            },
            data: data.clone(),
        };
        let payload = serde_json::json!({
            "webhook_id": hook.id,
            "delivery_id": delivery_id,
            "event": event_kind,
            "envelope": envelope,
        });
        let _ = JobsRepo::enqueue(&state.pool, "webhook.deliver", payload, 5, None, 5).await;
    }
}

pub fn webhook_crypto_key(state: &AppState) -> [u8; 32] {
    state.webhook_keyring.active_key_bytes()
}

pub async fn dispatch_webhook_delivery(
    state: &AppState,
    webhook_id: i64,
    delivery_id: &str,
    event_kind: &str,
    envelope: &Value,
    attempt: i32,
) -> Result<(), String> {
    let Some(hook) = WebhookRepo::get(&state.pool, webhook_id)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    if !hook.is_active {
        return Ok(());
    }

    let (secret, needs_reencrypt) =
        decrypt_webhook_secret_with_keyring(&state.webhook_keyring, &hook.secret_encrypted)
            .map_err(|e| e.to_string())?;
    if needs_reencrypt
        && let Ok(upgraded) = encrypt_webhook_secret_with_keyring(&state.webhook_keyring, &secret)
    {
        let _ = sqlx::query("UPDATE webhooks SET secret_encrypted = $2 WHERE id = $1")
            .bind(hook.id)
            .bind(upgraded)
            .execute(&state.pool)
            .await;
    }
    let raw_body = serde_json::to_vec(envelope).map_err(|e| e.to_string())?;
    let ts = Utc::now().timestamp();
    let sig_256 = sign_webhook_payload(&secret, ts, &raw_body);
    let sig_512 = sign_webhook_payload_512(&secret, ts, &raw_body);

    let parsed = Url::parse(&hook.target_url).map_err(|e| format!("invalid webhook URL: {e}"))?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return Err("Webhook target URL must use http:// or https://".to_string());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "Webhook URL missing host".to_string())?
        .to_string();
    let port = parsed.port_or_known_default().unwrap_or(443);

    let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|e| format!("DNS resolution failed: {e}"))?
        .collect();
    if resolved.is_empty() {
        return Err("DNS returned no addresses".to_string());
    }

    let allow_private = state.config.webhooks.allow_private_targets;
    if !allow_private {
        if let Ok(ip) = host
            .trim_matches(|c| c == '[' || c == ']')
            .parse::<std::net::IpAddr>()
            && !is_publicly_routable_ip(ip)
        {
            return Err("Webhook target IP blocked by SSRF policy".to_string());
        }
        for addr in &resolved {
            if !is_publicly_routable_ip(addr.ip()) {
                return Err("Webhook target resolved IP blocked by SSRF policy".to_string());
            }
        }
    }

    let pinned = resolved[0];
    let client = reqwest::Client::builder()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .resolve(&host, pinned)
        .user_agent("Boardwright-Webhooks/1.0")
        .build()
        .map_err(|e| e.to_string())?;

    let send_res = client
        .post(parsed.as_str())
        .header("content-type", "application/json")
        .header("x-boardwright-event", event_kind)
        .header("x-boardwright-delivery", delivery_id)
        .header("x-boardwright-timestamp", ts.to_string())
        .header("x-boardwright-signature-256", sig_256)
        .header("x-boardwright-signature-512", sig_512)
        .body(raw_body)
        .send()
        .await;

    match send_res {
        Ok(resp) => {
            let code = resp.status().as_u16();
            let status_i16 = i16::try_from(code).ok();
            let ok = resp.status().is_success();
            let _ = WebhookRepo::record_delivery(
                &state.pool,
                webhook_id,
                event_kind,
                envelope.clone(),
                status_i16,
                attempt,
                if ok { "delivered" } else { "failed" },
                None,
            )
            .await;
            if ok {
                Ok(())
            } else {
                Err(format!("HTTP {code}"))
            }
        }
        Err(e) => {
            let _ = WebhookRepo::record_delivery(
                &state.pool,
                webhook_id,
                event_kind,
                envelope.clone(),
                None,
                attempt,
                "failed",
                None,
            )
            .await;
            Err(e.to_string())
        }
    }
}
