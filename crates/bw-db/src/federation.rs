//! PostgreSQL repository for optional ActivityPub federation (actor keys & followers).

use bw_core::types::BoardId;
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

pub struct FederationRepo;

impl FederationRepo {
    pub async fn is_enabled(pool: &PgPool) -> Result<bool, DbError> {
        Ok(SettingsRepo::get_raw(pool, "federation.enabled")
            .await?
            .and_then(|v| v.as_bool())
            .unwrap_or(false))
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
