//! PostgreSQL background `jobs` queue (`FOR UPDATE SKIP LOCKED`), stale-lock reaper,
//! and maintenance pruning queries.

use bw_core::crypto::SecretKeyring;
use bw_core::totp::{decrypt_totp_secret_with_keyring, encrypt_totp_secret_with_keyring};
use bw_core::types::UserId;
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;
use crate::webhooks::{decrypt_webhook_secret_with_keyring, encrypt_webhook_secret_with_keyring};

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct JobRecord {
    pub id: i64,
    pub kind: String,
    pub payload: Value,
    pub status: String,
    pub priority: i16,
    pub run_at: DateTime<Utc>,
    pub attempts: i32,
    pub max_attempts: i32,
    pub last_error: Option<String>,
    pub locked_by: Option<String>,
    pub locked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct JobQueueCounts {
    pub pending: i64,
    pub running: i64,
    pub completed: i64,
    pub failed: i64,
    pub dead: i64,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct PruneSummary {
    pub sessions_deleted: u64,
    pub auth_tokens_deleted: u64,
    pub pending_2fa_deleted: u64,
    pub lockouts_deleted: u64,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct SecretRotationSummary {
    pub totp_checked: u64,
    pub totp_rotated: u64,
    pub webhooks_checked: u64,
    pub webhooks_rotated: u64,
}

pub struct JobsRepo;

impl JobsRepo {
    pub async fn enqueue(
        pool: &PgPool,
        kind: &str,
        payload: Value,
        priority: i16,
        run_at: Option<DateTime<Utc>>,
        max_attempts: i32,
    ) -> Result<JobRecord, DbError> {
        let rec = sqlx::query_as::<_, JobRecord>(
            "INSERT INTO jobs (kind, payload, priority, run_at, max_attempts)
             VALUES ($1, $2, $3, COALESCE($4, NOW()), $5)
             RETURNING id, kind, payload, status, priority, run_at, attempts, max_attempts,
                       last_error, locked_by, locked_at, created_at, updated_at",
        )
        .bind(kind)
        .bind(payload)
        .bind(priority)
        .bind(run_at)
        .bind(max_attempts.max(1))
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn claim_next(pool: &PgPool, worker_id: &str) -> Result<Option<JobRecord>, DbError> {
        let rec = sqlx::query_as::<_, JobRecord>(
            "WITH next_job AS (
                SELECT id
                FROM jobs
                WHERE status = 'pending' AND run_at <= NOW()
                ORDER BY priority DESC, run_at ASC, id ASC
                FOR UPDATE SKIP LOCKED
                LIMIT 1
            )
            UPDATE jobs j
            SET status = 'running',
                locked_by = $1,
                locked_at = NOW(),
                attempts = j.attempts + 1,
                updated_at = NOW()
            FROM next_job
            WHERE j.id = next_job.id
            RETURNING j.id, j.kind, j.payload, j.status, j.priority, j.run_at,
                      j.attempts, j.max_attempts, j.last_error, j.locked_by, j.locked_at,
                      j.created_at, j.updated_at",
        )
        .bind(worker_id)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn complete(pool: &PgPool, job_id: i64) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE jobs
             SET status = 'completed', locked_by = NULL, locked_at = NULL, updated_at = NOW()
             WHERE id = $1",
        )
        .bind(job_id)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn fail(
        pool: &PgPool,
        job_id: i64,
        error_msg: &str,
        retry_delay_secs: i64,
    ) -> Result<(), DbError> {
        let clean_err: String = error_msg.chars().take(1000).collect();
        sqlx::query(
            "UPDATE jobs
             SET status = CASE WHEN attempts >= max_attempts THEN 'dead' ELSE 'pending' END,
                 last_error = $2,
                 run_at = CASE
                     WHEN attempts >= max_attempts THEN run_at
                     ELSE NOW() + make_interval(secs => $3::double precision)
                 END,
                 locked_by = NULL,
                 locked_at = NULL,
                 updated_at = NOW()
             WHERE id = $1",
        )
        .bind(job_id)
        .bind(clean_err)
        .bind(retry_delay_secs.max(1) as f64)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn reap_stale_locks(pool: &PgPool, stale_after_secs: i64) -> Result<u64, DbError> {
        let res = sqlx::query(
            "UPDATE jobs
             SET status = CASE WHEN attempts >= max_attempts THEN 'dead' ELSE 'pending' END,
                 last_error = COALESCE(last_error, 'worker lock timed out'),
                 locked_by = NULL,
                 locked_at = NULL,
                 updated_at = NOW()
             WHERE status = 'running'
               AND locked_at < NOW() - make_interval(secs => $1::double precision)",
        )
        .bind(stale_after_secs.max(1) as f64)
        .execute(pool)
        .await?;
        Ok(res.rows_affected())
    }

    pub async fn queue_counts(pool: &PgPool) -> Result<JobQueueCounts, DbError> {
        let rows: Vec<(String, i64)> =
            sqlx::query_as("SELECT status, COUNT(*)::bigint FROM jobs GROUP BY status")
                .fetch_all(pool)
                .await?;
        let mut counts = JobQueueCounts::default();
        for (status, cnt) in rows {
            match status.as_str() {
                "pending" => counts.pending = cnt,
                "running" => counts.running = cnt,
                "completed" => counts.completed = cnt,
                "failed" => counts.failed = cnt,
                "dead" => counts.dead = cnt,
                _ => {}
            }
        }
        Ok(counts)
    }

    pub async fn list_recent(pool: &PgPool, limit: i64) -> Result<Vec<JobRecord>, DbError> {
        let rows = sqlx::query_as::<_, JobRecord>(
            "SELECT id, kind, payload, status, priority, run_at, attempts, max_attempts,
                    last_error, locked_by, locked_at, created_at, updated_at
             FROM jobs
             ORDER BY id DESC
             LIMIT $1",
        )
        .bind(limit.clamp(1, 200))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn prune_expired_auth_state(pool: &PgPool) -> Result<PruneSummary, DbError> {
        let s_del = sqlx::query("DELETE FROM sessions WHERE expires_at < NOW()")
            .execute(pool)
            .await?
            .rows_affected();
        let t_del = sqlx::query(
            "DELETE FROM auth_tokens WHERE expires_at < NOW() OR used_at IS NOT NULL AND created_at < NOW() - INTERVAL '7 days'",
        )
        .execute(pool)
        .await?
        .rows_affected();
        let c_del = sqlx::query("DELETE FROM pending_2fa_challenges WHERE expires_at < NOW()")
            .execute(pool)
            .await?
            .rows_affected();
        let l_del = sqlx::query(
            "DELETE FROM auth_lockouts WHERE (locked_until IS NULL OR locked_until < NOW()) AND updated_at < NOW() - INTERVAL '24 hours'",
        )
        .execute(pool)
        .await?
        .rows_affected();
        Ok(PruneSummary {
            sessions_deleted: s_del,
            auth_tokens_deleted: t_del,
            pending_2fa_deleted: c_del,
            lockouts_deleted: l_del,
        })
    }

    pub async fn prune_abandoned_attachments(
        pool: &PgPool,
        older_than_hours: i64,
    ) -> Result<Vec<(String, Option<String>)>, DbError> {
        let keys: Vec<(String, Option<String>)> = sqlx::query_as(
            "DELETE FROM attachments
             WHERE post_id IS NULL
               AND is_avatar = FALSE
               AND created_at < NOW() - make_interval(hours => $1::int)
             RETURNING storage_key, thumbnail_key",
        )
        .bind(i32::try_from(older_than_hours.max(1)).unwrap_or(24))
        .fetch_all(pool)
        .await?;
        Ok(keys)
    }

    /// Re-encrypts any `user_totp` or `webhooks` secrets using an older cipher version (e.g. `v1:`)
    /// or a fallback rotation key to the active key and cipher suite (`v2:` Dual-AEAD Cascade).
    pub async fn rotate_encrypted_secrets(
        pool: &PgPool,
        totp_keyring: &SecretKeyring,
        webhook_keyring: &SecretKeyring,
    ) -> Result<SecretRotationSummary, DbError> {
        let mut summary = SecretRotationSummary::default();

        let totp_rows: Vec<(i64, Vec<u8>)> =
            sqlx::query_as("SELECT user_id, secret_encrypted FROM user_totp")
                .fetch_all(pool)
                .await?;
        for (uid, blob) in totp_rows {
            summary.totp_checked += 1;
            let (plain, needs_reencrypt) = decrypt_totp_secret_with_keyring(
                totp_keyring,
                UserId(uid),
                &blob,
            )
            .map_err(|_| {
                DbError::InvalidInput(format!("failed to decrypt TOTP secret for user {uid}"))
            })?;
            if needs_reencrypt {
                let reencrypted =
                    encrypt_totp_secret_with_keyring(totp_keyring, UserId(uid), &plain).map_err(
                        |_| {
                            DbError::InvalidInput(format!(
                                "failed to re-encrypt TOTP secret for user {uid}"
                            ))
                        },
                    )?;
                sqlx::query("UPDATE user_totp SET secret_encrypted = $2 WHERE user_id = $1")
                    .bind(uid)
                    .bind(reencrypted)
                    .execute(pool)
                    .await?;
                summary.totp_rotated += 1;
            }
        }

        let webhook_rows: Vec<(i64, Vec<u8>)> =
            sqlx::query_as("SELECT id, secret_encrypted FROM webhooks")
                .fetch_all(pool)
                .await?;
        for (wid, blob) in webhook_rows {
            summary.webhooks_checked += 1;
            let (plain, needs_reencrypt) =
                decrypt_webhook_secret_with_keyring(webhook_keyring, &blob)?;
            if needs_reencrypt {
                let reencrypted = encrypt_webhook_secret_with_keyring(webhook_keyring, &plain)?;
                sqlx::query("UPDATE webhooks SET secret_encrypted = $2 WHERE id = $1")
                    .bind(wid)
                    .bind(reencrypted)
                    .execute(pool)
                    .await?;
                summary.webhooks_rotated += 1;
            }
        }

        Ok(summary)
    }
}
