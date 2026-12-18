//! PostgreSQL repositories for TOTP 2FA, recovery codes, invite codes, auth tokens, and bans.

use std::net::IpAddr;

use bw_core::types::{GroupId, UserId};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::types::ipnetwork::IpNetwork;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;

#[derive(Debug, Clone, FromRow)]
pub struct UserTotpRecord {
    pub user_id: i64,
    pub secret_encrypted: Vec<u8>,
    pub enabled: bool,
    pub last_used_time_step: Option<i64>,
    pub verified_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct Pending2faRecord {
    pub id: Vec<u8>,
    pub user_id: i64,
    pub remember_me: bool,
    pub attempts: i16,
    pub next_url: Option<String>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AuthTokenRecord {
    pub id: Vec<u8>,
    pub user_id: i64,
    pub purpose: String,
    pub payload: Value,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct InviteCodeRecord {
    pub id: i64,
    pub code_hint: String,
    pub created_by: Option<i64>,
    pub assign_group_id: Option<i64>,
    pub max_uses: Option<i32>,
    pub uses_count: i32,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct ConsumedInvite {
    pub invite_id: i64,
    pub created_by: Option<i64>,
    pub assign_group_id: Option<i64>,
}

pub struct AuthRepo;

impl AuthRepo {
    pub async fn get_user_totp(
        pool: &PgPool,
        user_id: UserId,
    ) -> Result<Option<UserTotpRecord>, DbError> {
        let rec = sqlx::query_as::<_, UserTotpRecord>(
            "SELECT user_id, secret_encrypted, enabled, last_used_time_step, verified_at
             FROM user_totp
             WHERE user_id = $1",
        )
        .bind(user_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    /// Inserts or replaces an unconfirmed (`enabled = FALSE`) TOTP setup secret.
    /// Structurally refuses to overwrite an already-enabled TOTP configuration.
    pub async fn upsert_pending_totp(
        pool: &PgPool,
        user_id: UserId,
        secret_encrypted: &[u8],
    ) -> Result<bool, DbError> {
        let res = sqlx::query(
            "INSERT INTO user_totp (user_id, secret_encrypted, enabled, last_used_time_step, verified_at)
             VALUES ($1, $2, FALSE, NULL, NULL)
             ON CONFLICT (user_id) DO UPDATE
             SET secret_encrypted = EXCLUDED.secret_encrypted,
                 enabled = FALSE,
                 last_used_time_step = NULL,
                 verified_at = NULL
             WHERE user_totp.enabled = FALSE",
        )
        .bind(user_id.0)
        .bind(secret_encrypted)
        .execute(pool)
        .await?;
        Ok(res.rows_affected() == 1)
    }

    pub async fn enable_user_totp(
        pool: &PgPool,
        user_id: UserId,
        time_step: i64,
        recovery_code_hashes: &[String],
    ) -> Result<bool, DbError> {
        let mut tx = pool.begin().await?;

        let updated = sqlx::query(
            "UPDATE user_totp
             SET enabled = TRUE,
                 last_used_time_step = $2,
                 verified_at = NOW()
             WHERE user_id = $1 AND enabled = FALSE",
        )
        .bind(user_id.0)
        .bind(time_step)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(false);
        }

        sqlx::query("DELETE FROM user_totp_recovery_codes WHERE user_id = $1")
            .bind(user_id.0)
            .execute(&mut *tx)
            .await?;

        for code_hash in recovery_code_hashes {
            sqlx::query(
                "INSERT INTO user_totp_recovery_codes (user_id, code_hash) VALUES ($1, $2)",
            )
            .bind(user_id.0)
            .bind(code_hash)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(true)
    }

    /// Atomically removes a user's TOTP secret, recovery codes, and any pending 2FA challenges.
    pub async fn disable_user_totp(pool: &PgPool, user_id: UserId) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("DELETE FROM user_totp WHERE user_id = $1")
            .bind(user_id.0)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM user_totp_recovery_codes WHERE user_id = $1")
            .bind(user_id.0)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM pending_2fa_challenges WHERE user_id = $1")
            .bind(user_id.0)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn count_unused_recovery_codes(
        pool: &PgPool,
        user_id: UserId,
    ) -> Result<i64, DbError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM user_totp_recovery_codes WHERE user_id = $1 AND used_at IS NULL",
        )
        .bind(user_id.0)
        .fetch_one(pool)
        .await?;
        Ok(count)
    }

    /// Atomically replaces all recovery codes for a user with active 2FA.
    pub async fn replace_recovery_codes(
        pool: &PgPool,
        user_id: UserId,
        recovery_code_hashes: &[String],
    ) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("DELETE FROM user_totp_recovery_codes WHERE user_id = $1")
            .bind(user_id.0)
            .execute(&mut *tx)
            .await?;
        for code_hash in recovery_code_hashes {
            sqlx::query(
                "INSERT INTO user_totp_recovery_codes (user_id, code_hash) VALUES ($1, $2)",
            )
            .bind(user_id.0)
            .bind(code_hash)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Atomically advances `last_used_time_step` to block concurrent/replayed codes in the same 30s step.
    pub async fn advance_totp_time_step(
        pool: &PgPool,
        user_id: UserId,
        time_step: i64,
    ) -> Result<bool, DbError> {
        let res = sqlx::query(
            "UPDATE user_totp
             SET last_used_time_step = $2
             WHERE user_id = $1
               AND enabled = TRUE
               AND (last_used_time_step IS NULL OR last_used_time_step < $2)",
        )
        .bind(user_id.0)
        .bind(time_step)
        .execute(pool)
        .await?;
        Ok(res.rows_affected() == 1)
    }

    pub async fn consume_recovery_code(
        pool: &PgPool,
        user_id: UserId,
        code_hash: &str,
    ) -> Result<bool, DbError> {
        Self::consume_recovery_code_any(pool, user_id, &[code_hash.to_string()]).await
    }

    /// Atomically marks the first matching unused recovery code across candidate keyring digests.
    pub async fn consume_recovery_code_any(
        pool: &PgPool,
        user_id: UserId,
        code_hashes: &[String],
    ) -> Result<bool, DbError> {
        if code_hashes.is_empty() {
            return Ok(false);
        }
        let res = sqlx::query(
            "WITH target AS (
                 SELECT id FROM user_totp_recovery_codes
                 WHERE user_id = $1 AND code_hash = ANY($2) AND used_at IS NULL
                 LIMIT 1
                 FOR UPDATE
             )
             UPDATE user_totp_recovery_codes r
             SET used_at = NOW()
             FROM target
             WHERE r.id = target.id",
        )
        .bind(user_id.0)
        .bind(code_hashes)
        .execute(pool)
        .await?;
        Ok(res.rows_affected() == 1)
    }

    pub async fn user_requires_2fa(pool: &PgPool, user_id: UserId) -> Result<bool, DbError> {
        let required: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1
                 FROM users u
                 JOIN groups g ON g.id = u.primary_group_id
                 WHERE u.id = $1 AND g.require_2fa = TRUE
                 UNION ALL
                 SELECT 1
                 FROM user_groups ug
                 JOIN groups g ON g.id = ug.group_id
                 WHERE ug.user_id = $1 AND g.require_2fa = TRUE
             )",
        )
        .bind(user_id.0)
        .fetch_one(pool)
        .await?;
        Ok(required)
    }

    /// Creates a new pending 2FA challenge after revoking any previous unused challenges
    /// for the same user (prevents parallel challenge accumulation).
    pub async fn create_pending_2fa(
        pool: &PgPool,
        token_hash: &[u8],
        user_id: UserId,
        remember_me: bool,
        next_url: Option<&str>,
        expires_at: DateTime<Utc>,
    ) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("DELETE FROM pending_2fa_challenges WHERE user_id = $1")
            .bind(user_id.0)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO pending_2fa_challenges (id, user_id, remember_me, next_url, expires_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(token_hash)
        .bind(user_id.0)
        .bind(remember_me)
        .bind(next_url)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn get_active_pending_2fa(
        pool: &PgPool,
        token_hash: &[u8],
    ) -> Result<Option<Pending2faRecord>, DbError> {
        let rec = sqlx::query_as::<_, Pending2faRecord>(
            "SELECT id, user_id, remember_me, attempts, next_url, expires_at
             FROM pending_2fa_challenges
             WHERE id = $1 AND expires_at > NOW() AND attempts < 5",
        )
        .bind(token_hash)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn increment_pending_2fa_attempts(
        pool: &PgPool,
        token_hash: &[u8],
    ) -> Result<i16, DbError> {
        let attempts: i16 = sqlx::query_scalar(
            "UPDATE pending_2fa_challenges
             SET attempts = attempts + 1
             WHERE id = $1
             RETURNING attempts",
        )
        .bind(token_hash)
        .fetch_one(pool)
        .await?;
        Ok(attempts)
    }

    pub async fn delete_pending_2fa(pool: &PgPool, token_hash: &[u8]) -> Result<(), DbError> {
        sqlx::query("DELETE FROM pending_2fa_challenges WHERE id = $1")
            .bind(token_hash)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn create_invite_code(
        pool: &PgPool,
        code_hash: &[u8],
        code_hint: &str,
        created_by: Option<UserId>,
        assign_group_id: Option<GroupId>,
        max_uses: Option<i32>,
        expires_at: Option<DateTime<Utc>>,
    ) -> Result<InviteCodeRecord, DbError> {
        let rec = sqlx::query_as::<_, InviteCodeRecord>(
            "INSERT INTO invite_codes (code_hash, code_hint, created_by, assign_group_id, max_uses, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6)
             RETURNING id, code_hint, created_by, assign_group_id, max_uses, uses_count, expires_at",
        )
        .bind(code_hash)
        .bind(code_hint)
        .bind(created_by.map(|u| u.0))
        .bind(assign_group_id.map(|g| g.0))
        .bind(max_uses)
        .bind(expires_at)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn consume_invite_code_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        code_hash: &[u8],
    ) -> Result<Option<ConsumedInvite>, DbError> {
        let row: Option<(i64, Option<i64>, Option<i64>)> = sqlx::query_as(
            "UPDATE invite_codes
             SET uses_count = uses_count + 1
             WHERE code_hash = $1
               AND revoked_at IS NULL
               AND (expires_at IS NULL OR expires_at > NOW())
               AND (max_uses IS NULL OR uses_count < max_uses)
             RETURNING id, created_by, assign_group_id",
        )
        .bind(code_hash)
        .fetch_optional(&mut **tx)
        .await?;

        Ok(
            row.map(|(invite_id, created_by, assign_group_id)| ConsumedInvite {
                invite_id,
                created_by,
                assign_group_id,
            }),
        )
    }

    pub async fn create_auth_token(
        pool: &PgPool,
        token_hash: &[u8],
        user_id: UserId,
        purpose: &str,
        payload: Value,
        expires_at: DateTime<Utc>,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO auth_tokens (id, user_id, purpose, payload, expires_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(token_hash)
        .bind(user_id.0)
        .bind(purpose)
        .bind(payload)
        .bind(expires_at)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn consume_auth_token(
        pool: &PgPool,
        token_hash: &[u8],
        purpose: &str,
    ) -> Result<Option<AuthTokenRecord>, DbError> {
        let rec = sqlx::query_as::<_, AuthTokenRecord>(
            "UPDATE auth_tokens
             SET used_at = NOW()
             WHERE id = $1
               AND purpose = $2
               AND used_at IS NULL
               AND expires_at > NOW()
             RETURNING id, user_id, purpose, payload, expires_at",
        )
        .bind(token_hash)
        .bind(purpose)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    /// Checks active bans matching `(user_id | email | ip_addr)` for any scope in `scopes`.
    pub async fn find_active_ban(
        pool: &PgPool,
        user_id: Option<UserId>,
        email: Option<&str>,
        ip_addr: Option<IpAddr>,
        scopes: &[&str],
    ) -> Result<Option<(String, Option<DateTime<Utc>>)>, DbError> {
        if scopes.is_empty() {
            return Ok(None);
        }
        let scope_vec: Vec<String> = scopes.iter().map(|s| (*s).to_string()).collect();
        let ip_net = ip_addr.map(IpNetwork::from);

        let row: Option<(String, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT b.reason, b.expires_at
             FROM bans b
             JOIN ban_rules br ON br.ban_id = b.id
             WHERE b.scope = ANY($1)
               AND (b.expires_at IS NULL OR b.expires_at > NOW())
               AND (
                   ($2::bigint IS NOT NULL AND br.rule_type = 'user_id' AND br.target_user_id = $2)
                   OR ($3::text IS NOT NULL AND br.rule_type = 'email_pattern' AND LOWER($3) LIKE LOWER(br.email_pattern))
                   OR ($4::inet IS NOT NULL AND br.rule_type = 'ip_cidr' AND br.ip_cidr >>= $4)
               )
             ORDER BY b.created_at DESC
             LIMIT 1",
        )
        .bind(&scope_vec)
        .bind(user_id.map(|u| u.0))
        .bind(email)
        .bind(ip_net)
        .fetch_optional(pool)
        .await?;

        Ok(row)
    }
}
