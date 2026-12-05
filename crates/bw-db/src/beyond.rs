//! v1.1 "Beyond Classic Forum" repositories: Threadmarks, cross-device Drafts,
//! RBAC-filtered Internal Backlinks, Accepted Solutions, Per-Topic Slow Mode, and Passkeys.

use bw_core::types::{BoardId, PostId, TopicId, UserId};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ThreadmarkRecord {
    pub id: i64,
    pub topic_id: i64,
    pub post_id: i64,
    pub label: String,
    pub category: String,
    pub created_by: Option<i64>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct PostDraftRecord {
    pub user_id: i64,
    pub scope_kind: String,
    pub target_id: i64,
    pub title: String,
    pub body_raw: String,
    pub body_format: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TopicBacklinkRecord {
    pub source_post_id: i64,
    pub source_topic_id: i64,
    pub source_topic_title: String,
    pub source_topic_slug: String,
    pub source_board_name: String,
    pub author_name: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TopicGalleryItem {
    pub attachment_id: i64,
    pub post_id: i64,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub author_name: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct UserPasskeyRecord {
    pub id: i64,
    pub user_id: i64,
    #[serde(skip_serializing)]
    pub credential_id: Vec<u8>,
    #[serde(skip_serializing)]
    pub public_key_cose: Vec<u8>,
    pub algorithm: i32,
    pub sign_count: i64,
    pub label: String,
    pub last_used_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WebAuthnChallengeRecord {
    pub challenge_hash: Vec<u8>,
    pub purpose: String,
    pub user_id: Option<i64>,
    pub expires_at: DateTime<Utc>,
}

pub struct ThreadmarkRepo;

impl ThreadmarkRepo {
    pub async fn upsert(
        pool: &PgPool,
        topic_id: TopicId,
        post_id: PostId,
        label: &str,
        category: &str,
        actor_id: UserId,
    ) -> Result<ThreadmarkRecord, DbError> {
        let clean_label: String = label.trim().chars().take(120).collect();
        if clean_label.is_empty() {
            return Err(DbError::InvalidInput(
                "Threadmark label cannot be empty.".to_string(),
            ));
        }
        let clean_cat: String = {
            let c = category.trim();
            if c.is_empty() {
                "Milestone".to_string()
            } else {
                c.chars().take(40).collect()
            }
        };
        let rec = sqlx::query_as::<_, ThreadmarkRecord>(
            "INSERT INTO topic_threadmarks (topic_id, post_id, label, category, created_by)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (post_id) DO UPDATE SET
                label = EXCLUDED.label,
                category = EXCLUDED.category
             RETURNING id, topic_id, post_id, label, category, created_by, created_at",
        )
        .bind(topic_id.0)
        .bind(post_id.0)
        .bind(clean_label)
        .bind(clean_cat)
        .bind(actor_id.0)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn delete_for_post(
        pool: &PgPool,
        topic_id: TopicId,
        post_id: PostId,
    ) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM topic_threadmarks WHERE topic_id = $1 AND post_id = $2")
            .bind(topic_id.0)
            .bind(post_id.0)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn list_for_topic(
        pool: &PgPool,
        topic_id: TopicId,
    ) -> Result<Vec<ThreadmarkRecord>, DbError> {
        let rows = sqlx::query_as::<_, ThreadmarkRecord>(
            "SELECT tm.id, tm.topic_id, tm.post_id, tm.label, tm.category, tm.created_by, tm.created_at
             FROM topic_threadmarks tm
             JOIN posts p ON p.id = tm.post_id
             WHERE tm.topic_id = $1
               AND p.deleted_at IS NULL
               AND p.is_approved = TRUE
             ORDER BY tm.post_id ASC",
        )
        .bind(topic_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Lists attachments posted inside `topic_id` for Thread Gallery mode.
    pub async fn list_topic_gallery(
        pool: &PgPool,
        topic_id: TopicId,
    ) -> Result<Vec<TopicGalleryItem>, DbError> {
        let rows = sqlx::query_as::<_, TopicGalleryItem>(
            "SELECT a.id AS attachment_id, a.post_id, a.filename, a.mime_type, a.size_bytes,
                    p.author_name_snapshot AS author_name, a.created_at
             FROM attachments a
             JOIN posts p ON p.id = a.post_id
             WHERE p.topic_id = $1
               AND p.deleted_at IS NULL
               AND p.is_approved = TRUE
               AND a.is_avatar = FALSE
             ORDER BY p.id ASC, a.id ASC
             LIMIT 200",
        )
        .bind(topic_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }
}

pub struct DraftRepo;

impl DraftRepo {
    pub async fn upsert(
        pool: &PgPool,
        user_id: UserId,
        scope_kind: &str,
        target_id: i64,
        title: &str,
        body_raw: &str,
        body_format: &str,
    ) -> Result<(), DbError> {
        if !matches!(scope_kind, "new_topic" | "reply" | "pm") {
            return Err(DbError::InvalidInput("Invalid draft scope".to_string()));
        }
        let clean_fmt = if body_format == "smf_bbcode" {
            "smf_bbcode"
        } else {
            "markdown"
        };
        let trimmed_title: String = title.chars().take(200).collect();
        let trimmed_body: String = body_raw.chars().take(100_000).collect();
        if trimmed_title.trim().is_empty() && trimmed_body.trim().is_empty() {
            Self::delete(pool, user_id, scope_kind, target_id).await?;
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO post_drafts (user_id, scope_kind, target_id, title, body_raw, body_format, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, NOW())
             ON CONFLICT (user_id, scope_kind, target_id) DO UPDATE SET
                title = EXCLUDED.title,
                body_raw = EXCLUDED.body_raw,
                body_format = EXCLUDED.body_format,
                updated_at = NOW()",
        )
        .bind(user_id.0)
        .bind(scope_kind)
        .bind(target_id)
        .bind(trimmed_title)
        .bind(trimmed_body)
        .bind(clean_fmt)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn get(
        pool: &PgPool,
        user_id: UserId,
        scope_kind: &str,
        target_id: i64,
    ) -> Result<Option<PostDraftRecord>, DbError> {
        let rec = sqlx::query_as::<_, PostDraftRecord>(
            "SELECT user_id, scope_kind, target_id, title, body_raw, body_format, updated_at
             FROM post_drafts
             WHERE user_id = $1 AND scope_kind = $2 AND target_id = $3",
        )
        .bind(user_id.0)
        .bind(scope_kind)
        .bind(target_id)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn delete(
        pool: &PgPool,
        user_id: UserId,
        scope_kind: &str,
        target_id: i64,
    ) -> Result<(), DbError> {
        sqlx::query(
            "DELETE FROM post_drafts WHERE user_id = $1 AND scope_kind = $2 AND target_id = $3",
        )
        .bind(user_id.0)
        .bind(scope_kind)
        .bind(target_id)
        .execute(pool)
        .await?;
        Ok(())
    }
}

pub struct BacklinkRepo;

impl BacklinkRepo {
    /// Extracts internal `/topics/{id}` and `/posts/{id}` links from `body_raw`, resolves target
    /// topic IDs (excluding self-links to `source_topic_id`), and replaces `topic_backlinks` rows
    /// for `source_post_id`.
    pub async fn sync_for_post(
        pool: &PgPool,
        source_post_id: PostId,
        source_topic_id: TopicId,
        body_raw: &str,
    ) -> Result<usize, DbError> {
        let (direct_topic_ids, post_ids) =
            bw_core::media::extract_internal_topic_and_post_refs(body_raw);

        let mut target_topics: Vec<i64> = direct_topic_ids;
        if !post_ids.is_empty() {
            let resolved: Vec<i64> = sqlx::query_scalar(
                "SELECT DISTINCT topic_id FROM posts WHERE id = ANY($1) AND deleted_at IS NULL",
            )
            .bind(&post_ids)
            .fetch_all(pool)
            .await?;
            target_topics.extend(resolved);
        }
        target_topics.sort_unstable();
        target_topics.dedup();
        target_topics.retain(|&tid| tid != source_topic_id.0);

        sqlx::query("DELETE FROM topic_backlinks WHERE source_post_id = $1")
            .bind(source_post_id.0)
            .execute(pool)
            .await?;

        if target_topics.is_empty() {
            return Ok(0);
        }

        // Only link to topics that actually exist and are not deleted.
        let valid_targets: Vec<i64> =
            sqlx::query_scalar("SELECT id FROM topics WHERE id = ANY($1) AND deleted_at IS NULL")
                .bind(&target_topics)
                .fetch_all(pool)
                .await?;

        for tid in &valid_targets {
            sqlx::query(
                "INSERT INTO topic_backlinks (source_post_id, source_topic_id, target_topic_id)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (source_post_id, target_topic_id) DO NOTHING",
            )
            .bind(source_post_id.0)
            .bind(source_topic_id.0)
            .bind(*tid)
            .execute(pool)
            .await?;
        }
        Ok(valid_targets.len())
    }

    /// Lists distinct topics referencing `target_topic_id`, strictly filtered to boards in
    /// `allowed_boards` so private-board topic titles never leak!
    pub async fn list_for_topic_rbac(
        pool: &PgPool,
        target_topic_id: TopicId,
        allowed_boards: &[BoardId],
    ) -> Result<Vec<TopicBacklinkRecord>, DbError> {
        if allowed_boards.is_empty() {
            return Ok(Vec::new());
        }
        let board_ids: Vec<i64> = allowed_boards.iter().map(|b| b.0).collect();
        let rows = sqlx::query_as::<_, TopicBacklinkRecord>(
            "SELECT DISTINCT ON (tb.source_topic_id)
                    tb.source_post_id,
                    tb.source_topic_id,
                    t.title AS source_topic_title,
                    t.slug AS source_topic_slug,
                    b.name AS source_board_name,
                    p.author_name_snapshot AS author_name,
                    tb.created_at
             FROM topic_backlinks tb
             JOIN posts p ON p.id = tb.source_post_id
             JOIN topics t ON t.id = tb.source_topic_id
             JOIN boards b ON b.id = t.board_id
             WHERE tb.target_topic_id = $1
               AND t.board_id = ANY($2)
               AND p.deleted_at IS NULL
               AND p.is_approved = TRUE
               AND t.deleted_at IS NULL
               AND t.is_approved = TRUE
             ORDER BY tb.source_topic_id, tb.created_at DESC
             LIMIT 25",
        )
        .bind(target_topic_id.0)
        .bind(&board_ids)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }
}

pub struct SolutionRepo;

impl SolutionRepo {
    pub async fn board_solutions_enabled(
        pool: &PgPool,
        board_id: BoardId,
    ) -> Result<bool, DbError> {
        let enabled: Option<bool> =
            sqlx::query_scalar("SELECT enable_solutions FROM boards WHERE id = $1")
                .bind(board_id.0)
                .fetch_optional(pool)
                .await?;
        Ok(enabled.unwrap_or(false))
    }

    pub async fn set_board_solutions_enabled(
        pool: &PgPool,
        board_id: BoardId,
        enabled: bool,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE boards SET enable_solutions = $2 WHERE id = $1")
            .bind(board_id.0)
            .bind(enabled)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn get_topic_solution_post_id(
        pool: &PgPool,
        topic_id: TopicId,
    ) -> Result<Option<i64>, DbError> {
        let pid: Option<Option<i64>> =
            sqlx::query_scalar("SELECT solution_post_id FROM topics WHERE id = $1")
                .bind(topic_id.0)
                .fetch_optional(pool)
                .await?;
        Ok(pid.flatten())
    }

    /// Returns the set of topic IDs from `topic_ids` that currently have an accepted solution.
    pub async fn solved_topic_ids(
        pool: &PgPool,
        topic_ids: &[i64],
    ) -> Result<std::collections::HashSet<i64>, DbError> {
        if topic_ids.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        let ids: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM topics WHERE id = ANY($1) AND solution_post_id IS NOT NULL",
        )
        .bind(topic_ids)
        .fetch_all(pool)
        .await?;
        Ok(ids.into_iter().collect())
    }

    /// Marks `post_id` (or clears if `None`) as the accepted solution for `topic_id`.
    pub async fn set_topic_solution(
        pool: &PgPool,
        topic_id: TopicId,
        post_id: Option<PostId>,
    ) -> Result<(), DbError> {
        if let Some(pid) = post_id {
            let belongs: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                    SELECT 1 FROM posts
                    WHERE id = $1 AND topic_id = $2 AND deleted_at IS NULL AND is_approved = TRUE
                 )",
            )
            .bind(pid.0)
            .bind(topic_id.0)
            .fetch_one(pool)
            .await?;
            if !belongs {
                return Err(DbError::InvalidInput(
                    "Solution post does not belong to this topic.".to_string(),
                ));
            }
        }
        sqlx::query("UPDATE topics SET solution_post_id = $2, updated_at = NOW() WHERE id = $1")
            .bind(topic_id.0)
            .bind(post_id.map(|p| p.0))
            .execute(pool)
            .await?;
        Ok(())
    }
}

pub struct SlowModeRepo;

impl SlowModeRepo {
    pub async fn get_topic_slow_mode(pool: &PgPool, topic_id: TopicId) -> Result<i32, DbError> {
        let secs: Option<i32> =
            sqlx::query_scalar("SELECT slow_mode_seconds FROM topics WHERE id = $1")
                .bind(topic_id.0)
                .fetch_optional(pool)
                .await?;
        Ok(secs.unwrap_or(0))
    }

    pub async fn set_topic_slow_mode(
        pool: &PgPool,
        topic_id: TopicId,
        seconds: i32,
    ) -> Result<(), DbError> {
        let clamped = seconds.clamp(0, 86_400);
        sqlx::query("UPDATE topics SET slow_mode_seconds = $2, updated_at = NOW() WHERE id = $1")
            .bind(topic_id.0)
            .bind(clamped)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Returns remaining seconds a user must wait before replying in a slow-mode topic, or `None`
    /// if allowed immediately.
    pub async fn remaining_cooldown_secs(
        pool: &PgPool,
        topic_id: TopicId,
        user_id: UserId,
        slow_mode_seconds: i32,
    ) -> Result<Option<i64>, DbError> {
        if slow_mode_seconds <= 0 {
            return Ok(None);
        }
        let last_posted: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT MAX(created_at)
             FROM posts
             WHERE topic_id = $1 AND author_id = $2 AND deleted_at IS NULL",
        )
        .bind(topic_id.0)
        .bind(user_id.0)
        .fetch_one(pool)
        .await?;

        let Some(last) = last_posted else {
            return Ok(None);
        };
        let elapsed = (Utc::now() - last).num_seconds();
        let wait = i64::from(slow_mode_seconds) - elapsed;
        if wait > 0 { Ok(Some(wait)) } else { Ok(None) }
    }
}

pub struct PasskeyRepo;

impl PasskeyRepo {
    pub async fn store_challenge(
        pool: &PgPool,
        challenge_hash: &[u8],
        purpose: &str,
        user_id: Option<UserId>,
        ttl_seconds: i64,
    ) -> Result<(), DbError> {
        let exp = Utc::now() + chrono::Duration::seconds(ttl_seconds.clamp(30, 600));
        sqlx::query(
            "INSERT INTO webauthn_challenges (challenge_hash, purpose, user_id, expires_at)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(challenge_hash)
        .bind(purpose)
        .bind(user_id.map(|u| u.0))
        .bind(exp)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Atomically consumes a single-use unexpired WebAuthn challenge.
    pub async fn consume_challenge(
        pool: &PgPool,
        challenge_hash: &[u8],
        purpose: &str,
    ) -> Result<Option<WebAuthnChallengeRecord>, DbError> {
        let rec = sqlx::query_as::<_, WebAuthnChallengeRecord>(
            "DELETE FROM webauthn_challenges
             WHERE challenge_hash = $1 AND purpose = $2 AND expires_at > NOW()
             RETURNING challenge_hash, purpose, user_id, expires_at",
        )
        .bind(challenge_hash)
        .bind(purpose)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn create_passkey(
        pool: &PgPool,
        user_id: UserId,
        credential_id: &[u8],
        public_key_cose: &[u8],
        algorithm: i32,
        sign_count: u32,
        label: &str,
    ) -> Result<UserPasskeyRecord, DbError> {
        let clean_label: String = {
            let l = label.trim();
            if l.is_empty() {
                "Passkey".to_string()
            } else {
                l.chars().take(64).collect()
            }
        };
        let rec = sqlx::query_as::<_, UserPasskeyRecord>(
            "INSERT INTO user_passkeys (user_id, credential_id, public_key_cose, algorithm, sign_count, label)
             VALUES ($1, $2, $3, $4, $5, $6)
             RETURNING id, user_id, credential_id, public_key_cose, algorithm, sign_count, label, last_used_at, created_at",
        )
        .bind(user_id.0)
        .bind(credential_id)
        .bind(public_key_cose)
        .bind(algorithm)
        .bind(i64::from(sign_count))
        .bind(clean_label)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn find_by_credential_id(
        pool: &PgPool,
        credential_id: &[u8],
    ) -> Result<Option<UserPasskeyRecord>, DbError> {
        let rec = sqlx::query_as::<_, UserPasskeyRecord>(
            "SELECT id, user_id, credential_id, public_key_cose, algorithm, sign_count, label, last_used_at, created_at
             FROM user_passkeys WHERE credential_id = $1",
        )
        .bind(credential_id)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn list_for_user(
        pool: &PgPool,
        user_id: UserId,
    ) -> Result<Vec<UserPasskeyRecord>, DbError> {
        let rows = sqlx::query_as::<_, UserPasskeyRecord>(
            "SELECT id, user_id, credential_id, public_key_cose, algorithm, sign_count, label, last_used_at, created_at
             FROM user_passkeys WHERE user_id = $1 ORDER BY created_at DESC",
        )
        .bind(user_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn update_sign_count(
        pool: &PgPool,
        passkey_id: i64,
        new_sign_count: u32,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE user_passkeys SET sign_count = $2, last_used_at = NOW() WHERE id = $1")
            .bind(passkey_id)
            .bind(i64::from(new_sign_count))
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn delete_for_user(
        pool: &PgPool,
        user_id: UserId,
        passkey_id: i64,
    ) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM user_passkeys WHERE id = $1 AND user_id = $2")
            .bind(passkey_id)
            .bind(user_id.0)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }
}
