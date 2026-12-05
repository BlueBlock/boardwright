//! PostgreSQL repository for optional ActivityPub federation (actor keys & followers).

use bw_core::types::{BoardId, PostId, UserId};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;
use crate::settings::SettingsRepo;

#[derive(Debug, Clone, FromRow)]
pub struct ApActorKeyRecord {
    pub actor_key: String,
    pub spki_pem: String,
    pub pkcs8_encrypted: String,
    pub mldsa87_public_key_hex: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ApFollowerRecord {
    pub id: i64,
    pub board_id: Option<i64>,
    pub follower_actor_uri: String,
    pub follower_inbox_uri: String,
    pub follow_activity_id: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ApDomainBlockRecord {
    pub domain: String,
    pub policy: String,
    pub reason: String,
    pub created_by: Option<i64>,
    pub created_at: DateTime<Utc>,
}

pub struct FederationRepo;

impl FederationRepo {
    pub async fn is_enabled(pool: &PgPool) -> Result<bool, DbError> {
        Ok(SettingsRepo::get_raw(pool, "federation.enabled")
            .await?
            .and_then(|v| v.as_bool())
            .unwrap_or(false))
    }

    pub async fn allow_remote_replies(pool: &PgPool) -> Result<bool, DbError> {
        Ok(
            SettingsRepo::get_raw(pool, "federation.allow_remote_replies")
                .await?
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        )
    }

    pub async fn moderate_remote_replies(pool: &PgPool) -> Result<bool, DbError> {
        Ok(
            SettingsRepo::get_raw(pool, "federation.moderate_remote_replies")
                .await?
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
        )
    }

    /// Normalizes a domain name (strips scheme/path/port/leading dots, lowercases).
    #[must_use]
    pub fn normalize_domain(raw: &str) -> String {
        let trimmed = raw.trim().to_ascii_lowercase();
        let no_scheme = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"))
            .unwrap_or(&trimmed);
        let host_port = no_scheme.split('/').next().unwrap_or("");
        let host = host_port.split(':').next().unwrap_or("");
        host.trim_matches('.').to_string()
    }

    /// Returns `Some(policy)` if `host` or any parent domain of `host` is blocked in `ap_domain_blocks`.
    pub async fn domain_block_policy(pool: &PgPool, host: &str) -> Result<Option<String>, DbError> {
        let norm = Self::normalize_domain(host);
        if norm.is_empty() {
            return Ok(None);
        }
        // Build candidate suffix domains: "sub.bad.example" -> ["sub.bad.example", "bad.example"]
        let parts: Vec<&str> = norm.split('.').collect();
        let mut candidates = Vec::new();
        for i in 0..parts.len() {
            let suffix = parts[i..].join(".");
            if suffix.contains('.') {
                candidates.push(suffix);
            }
        }
        if candidates.is_empty() {
            candidates.push(norm);
        }
        let policy: Option<String> = sqlx::query_scalar(
            "SELECT policy
             FROM ap_domain_blocks
             WHERE domain = ANY($1)
             ORDER BY CASE policy WHEN 'suspend' THEN 0 ELSE 1 END
             LIMIT 1",
        )
        .bind(&candidates)
        .fetch_optional(pool)
        .await?;
        Ok(policy)
    }

    pub async fn block_domain(
        pool: &PgPool,
        raw_domain: &str,
        policy: &str,
        reason: &str,
        created_by: Option<UserId>,
    ) -> Result<ApDomainBlockRecord, DbError> {
        let domain = Self::normalize_domain(raw_domain);
        if domain.is_empty()
            || !domain.contains('.')
            || domain.len() > 253
            || !domain
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        {
            return Err(DbError::InvalidInput(
                "Enter a valid domain name (e.g. spam.example).".to_string(),
            ));
        }
        let clean_policy = if policy.eq_ignore_ascii_case("silence") {
            "silence"
        } else {
            "suspend"
        };
        let clean_reason: String = reason.trim().chars().take(500).collect();

        let rec = sqlx::query_as::<_, ApDomainBlockRecord>(
            "INSERT INTO ap_domain_blocks (domain, policy, reason, created_by)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (domain) DO UPDATE SET
                policy = EXCLUDED.policy,
                reason = EXCLUDED.reason,
                created_by = EXCLUDED.created_by
             RETURNING domain, policy, reason, created_by, created_at",
        )
        .bind(&domain)
        .bind(clean_policy)
        .bind(&clean_reason)
        .bind(created_by.map(|u| u.0))
        .fetch_one(pool)
        .await?;

        // Immediately purge followers belonging to suspended domains (and subdomains).
        if clean_policy == "suspend" {
            let exact_pattern = format!("https://{domain}/%");
            let sub_pattern = format!("https://%.{domain}/%");
            let _ = sqlx::query(
                "DELETE FROM ap_followers
                 WHERE lower(follower_actor_uri) LIKE $1
                    OR lower(follower_actor_uri) LIKE $2",
            )
            .bind(&exact_pattern)
            .bind(&sub_pattern)
            .execute(pool)
            .await?;
        }
        Ok(rec)
    }

    pub async fn unblock_domain(pool: &PgPool, raw_domain: &str) -> Result<u64, DbError> {
        let domain = Self::normalize_domain(raw_domain);
        let res = sqlx::query("DELETE FROM ap_domain_blocks WHERE domain = $1")
            .bind(&domain)
            .execute(pool)
            .await?;
        Ok(res.rows_affected())
    }

    pub async fn list_domain_blocks(pool: &PgPool) -> Result<Vec<ApDomainBlockRecord>, DbError> {
        let rows = sqlx::query_as::<_, ApDomainBlockRecord>(
            "SELECT domain, policy, reason, created_by, created_at
             FROM ap_domain_blocks
             ORDER BY created_at DESC, domain ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn has_remote_activity(pool: &PgPool, activity_id: &str) -> Result<bool, DbError> {
        let found: Option<i64> =
            sqlx::query_scalar("SELECT post_id FROM ap_remote_posts WHERE activity_id = $1")
                .bind(activity_id)
                .fetch_optional(pool)
                .await?;
        Ok(found.is_some())
    }

    pub async fn record_remote_post(
        pool: &PgPool,
        activity_id: &str,
        remote_actor_uri: &str,
        remote_domain: &str,
        post_id: PostId,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO ap_remote_posts (activity_id, remote_actor_uri, remote_domain, post_id)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (activity_id) DO NOTHING",
        )
        .bind(activity_id)
        .bind(remote_actor_uri)
        .bind(remote_domain)
        .bind(post_id.0)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn get_actor_key(
        pool: &PgPool,
        actor_key: &str,
    ) -> Result<Option<ApActorKeyRecord>, DbError> {
        let row = sqlx::query_as::<_, ApActorKeyRecord>(
            "SELECT actor_key, spki_pem, pkcs8_encrypted, mldsa87_public_key_hex, created_at
             FROM ap_actor_keys
             WHERE actor_key = $1",
        )
        .bind(actor_key)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    pub async fn upsert_actor_key(
        pool: &PgPool,
        actor_key: &str,
        spki_pem: &str,
        pkcs8_encrypted: &str,
        mldsa87_public_key_hex: &str,
    ) -> Result<ApActorKeyRecord, DbError> {
        let row = sqlx::query_as::<_, ApActorKeyRecord>(
            "INSERT INTO ap_actor_keys (actor_key, spki_pem, pkcs8_encrypted, mldsa87_public_key_hex)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (actor_key) DO UPDATE SET
                actor_key = ap_actor_keys.actor_key
             RETURNING actor_key, spki_pem, pkcs8_encrypted, mldsa87_public_key_hex, created_at",
        )
        .bind(actor_key)
        .bind(spki_pem)
        .bind(pkcs8_encrypted)
        .bind(mldsa87_public_key_hex)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    pub async fn upsert_follower(
        pool: &PgPool,
        board_id: Option<BoardId>,
        follower_actor_uri: &str,
        follower_inbox_uri: &str,
        follow_activity_id: &str,
    ) -> Result<(), DbError> {
        let actor = follower_actor_uri.trim();
        let inbox = follower_inbox_uri.trim();
        if actor.is_empty() || inbox.is_empty() {
            return Err(DbError::InvalidInput(
                "follower actor and inbox URIs are required".to_string(),
            ));
        }
        if let Some(bid) = board_id {
            sqlx::query(
                "INSERT INTO ap_followers (board_id, follower_actor_uri, follower_inbox_uri, follow_activity_id)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (board_id, follower_actor_uri) WHERE board_id IS NOT NULL
                 DO UPDATE SET
                    follower_inbox_uri = EXCLUDED.follower_inbox_uri,
                    follow_activity_id = EXCLUDED.follow_activity_id",
            )
            .bind(bid.0)
            .bind(actor)
            .bind(inbox)
            .bind(follow_activity_id)
            .execute(pool)
            .await?;
        } else {
            sqlx::query(
                "INSERT INTO ap_followers (board_id, follower_actor_uri, follower_inbox_uri, follow_activity_id)
                 VALUES (NULL, $1, $2, $3)
                 ON CONFLICT (follower_actor_uri) WHERE board_id IS NULL
                 DO UPDATE SET
                    follower_inbox_uri = EXCLUDED.follower_inbox_uri,
                    follow_activity_id = EXCLUDED.follow_activity_id",
            )
            .bind(actor)
            .bind(inbox)
            .bind(follow_activity_id)
            .execute(pool)
            .await?;
        }
        Ok(())
    }

    pub async fn remove_follower(
        pool: &PgPool,
        board_id: Option<BoardId>,
        follower_actor_uri: &str,
    ) -> Result<u64, DbError> {
        let res = if let Some(bid) = board_id {
            sqlx::query("DELETE FROM ap_followers WHERE board_id = $1 AND follower_actor_uri = $2")
                .bind(bid.0)
                .bind(follower_actor_uri.trim())
                .execute(pool)
                .await?
        } else {
            sqlx::query(
                "DELETE FROM ap_followers WHERE board_id IS NULL AND follower_actor_uri = $1",
            )
            .bind(follower_actor_uri.trim())
            .execute(pool)
            .await?
        };
        Ok(res.rows_affected())
    }

    pub async fn list_followers_for_board(
        pool: &PgPool,
        board_id: Option<BoardId>,
    ) -> Result<Vec<ApFollowerRecord>, DbError> {
        let rows = if let Some(bid) = board_id {
            sqlx::query_as::<_, ApFollowerRecord>(
                "SELECT id, board_id, follower_actor_uri, follower_inbox_uri, follow_activity_id, created_at
                 FROM ap_followers
                 WHERE board_id = $1
                 ORDER BY created_at DESC",
            )
            .bind(bid.0)
            .fetch_all(pool)
            .await?
        } else {
            sqlx::query_as::<_, ApFollowerRecord>(
                "SELECT id, board_id, follower_actor_uri, follower_inbox_uri, follow_activity_id, created_at
                 FROM ap_followers
                 WHERE board_id IS NULL
                 ORDER BY created_at DESC",
            )
            .fetch_all(pool)
            .await?
        };
        Ok(rows)
    }

    pub async fn count_followers(pool: &PgPool, board_id: Option<BoardId>) -> Result<i64, DbError> {
        let n: i64 = if let Some(bid) = board_id {
            sqlx::query_scalar("SELECT COUNT(*)::bigint FROM ap_followers WHERE board_id = $1")
                .bind(bid.0)
                .fetch_one(pool)
                .await?
        } else {
            sqlx::query_scalar("SELECT COUNT(*)::bigint FROM ap_followers")
                .fetch_one(pool)
                .await?
        };
        Ok(n)
    }
}
