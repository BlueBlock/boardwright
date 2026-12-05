//! Outgoing webhook registry, AEAD secret encryption, and delivery log repository.

use bw_core::crypto::{SecretKeyring, decrypt_any_version, encrypt_v2_cascade};
use bw_core::types::UserId;
use chrono::{DateTime, Utc};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;

pub const WEBHOOK_AAD: &[u8] = b"bw:webhook:v1";

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct WebhookRecord {
    pub id: i64,
    pub name: String,
    pub target_url: String,
    #[serde(skip_serializing)]
    pub secret_encrypted: Vec<u8>,
    pub events: Vec<String>,
    pub is_active: bool,
    pub created_by: Option<i64>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct WebhookDeliveryRecord {
    pub id: i64,
    pub webhook_id: i64,
    pub event_kind: String,
    pub payload: Value,
    pub response_status: Option<i16>,
    pub attempts: i32,
    pub status: String,
    pub next_retry_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

/// Encrypts a webhook secret using `v2:` Dual-AEAD Cascade (`XChaCha20-Poly1305` wrapping `AES-256-GCM`).
pub fn encrypt_webhook_secret(key: &[u8; 32], secret: &[u8]) -> Result<Vec<u8>, DbError> {
    encrypt_v2_cascade(key, WEBHOOK_AAD, secret)
        .map_err(|_| DbError::InvalidInput("webhook secret encryption failed".to_string()))
}

/// Encrypts a webhook secret using a crypto-agile `SecretKeyring`.
pub fn encrypt_webhook_secret_with_keyring(
    keyring: &SecretKeyring,
    secret: &[u8],
) -> Result<Vec<u8>, DbError> {
    keyring
        .encrypt(WEBHOOK_AAD, secret)
        .map_err(|_| DbError::InvalidInput("webhook secret encryption failed".to_string()))
}

/// Decrypts a webhook secret (supports both `v2:` Cascade and legacy `v1:` blobs).
pub fn decrypt_webhook_secret(key: &[u8; 32], blob: &[u8]) -> Result<Vec<u8>, DbError> {
    decrypt_any_version(key, WEBHOOK_AAD, blob)
        .map_err(|_| DbError::InvalidInput("webhook secret decryption failed".to_string()))
}

/// Decrypts a webhook secret with a multi-key `SecretKeyring`, returning `(secret, needs_reencrypt)`.
pub fn decrypt_webhook_secret_with_keyring(
    keyring: &SecretKeyring,
    blob: &[u8],
) -> Result<(Vec<u8>, bool), DbError> {
    let (pt, needs_reencrypt) = keyring
        .decrypt_with_status(WEBHOOK_AAD, blob)
        .map_err(|_| DbError::InvalidInput("webhook secret decryption failed".to_string()))?;
    Ok((pt.to_vec(), needs_reencrypt))
}

#[must_use]
pub fn generate_webhook_secret() -> String {
    let mut raw = [0u8; 32];
    OsRng.fill_bytes(&mut raw);
    format!("whsec_{}", hex::encode(raw))
}

pub struct WebhookRepo;

impl WebhookRepo {
    pub async fn create(
        pool: &PgPool,
        key: &[u8; 32],
        name: &str,
        target_url: &str,
        events: &[String],
        created_by: Option<UserId>,
    ) -> Result<(WebhookRecord, String), DbError> {
        let plain_secret = generate_webhook_secret();
        let encrypted = encrypt_webhook_secret(key, plain_secret.as_bytes())?;
        let rec = sqlx::query_as::<_, WebhookRecord>(
            "INSERT INTO webhooks (name, target_url, secret_encrypted, events, is_active, created_by)
             VALUES ($1, $2, $3, $4, TRUE, $5)
             RETURNING id, name, target_url, secret_encrypted, events, is_active, created_by, created_at",
        )
        .bind(name.trim())
        .bind(target_url.trim())
        .bind(encrypted)
        .bind(events)
        .bind(created_by.map(|u| u.0))
        .fetch_one(pool)
        .await?;
        Ok((rec, plain_secret))
    }

    pub async fn get(pool: &PgPool, id: i64) -> Result<Option<WebhookRecord>, DbError> {
        Ok(sqlx::query_as::<_, WebhookRecord>(
            "SELECT id, name, target_url, secret_encrypted, events, is_active, created_by, created_at
             FROM webhooks WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?)
    }

    pub async fn list_all(pool: &PgPool) -> Result<Vec<WebhookRecord>, DbError> {
        Ok(sqlx::query_as::<_, WebhookRecord>(
            "SELECT id, name, target_url, secret_encrypted, events, is_active, created_by, created_at
             FROM webhooks ORDER BY id ASC",
        )
        .fetch_all(pool)
        .await?)
    }

    pub async fn list_matching_active(
        pool: &PgPool,
        event_kind: &str,
    ) -> Result<Vec<WebhookRecord>, DbError> {
        Ok(sqlx::query_as::<_, WebhookRecord>(
            "SELECT id, name, target_url, secret_encrypted, events, is_active, created_by, created_at
             FROM webhooks
             WHERE is_active = TRUE AND ($1 = ANY(events) OR '*' = ANY(events))
             ORDER BY id ASC",
        )
        .bind(event_kind)
        .fetch_all(pool)
        .await?)
    }

    pub async fn set_active(pool: &PgPool, id: i64, active: bool) -> Result<(), DbError> {
        sqlx::query("UPDATE webhooks SET is_active = $2 WHERE id = $1")
            .bind(id)
            .bind(active)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn rotate_secret(pool: &PgPool, key: &[u8; 32], id: i64) -> Result<String, DbError> {
        let plain_secret = generate_webhook_secret();
        let encrypted = encrypt_webhook_secret(key, plain_secret.as_bytes())?;
        sqlx::query("UPDATE webhooks SET secret_encrypted = $2 WHERE id = $1")
            .bind(id)
            .bind(encrypted)
            .execute(pool)
            .await?;
        Ok(plain_secret)
    }

    pub async fn delete(pool: &PgPool, id: i64) -> Result<(), DbError> {
        sqlx::query("DELETE FROM webhooks WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn record_delivery(
        pool: &PgPool,
        webhook_id: i64,
        event_kind: &str,
        payload: Value,
        response_status: Option<i16>,
        attempts: i32,
        status: &str,
        next_retry_at: Option<DateTime<Utc>>,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO webhook_deliveries
             (webhook_id, event_kind, payload, response_status, attempts, status, next_retry_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(webhook_id)
        .bind(event_kind)
        .bind(payload)
        .bind(response_status)
        .bind(attempts)
        .bind(status)
        .bind(next_retry_at)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn list_recent_deliveries(
        pool: &PgPool,
        limit: i64,
    ) -> Result<Vec<WebhookDeliveryRecord>, DbError> {
        Ok(sqlx::query_as::<_, WebhookDeliveryRecord>(
            "SELECT id, webhook_id, event_kind, payload, response_status, attempts, status, next_retry_at, created_at
             FROM webhook_deliveries
             ORDER BY id DESC
             LIMIT $1",
        )
        .bind(limit.clamp(1, 200))
        .fetch_all(pool)
        .await?)
    }
}
