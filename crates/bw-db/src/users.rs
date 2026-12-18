//! PostgreSQL repositories for users, sessions, and `auth_lockouts`.

use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, GroupId, PasswordScheme, PostId, TopicId, UserId,
};
use chrono::{DateTime, Duration, Utc};
use sqlx::types::ipnetwork::IpNetwork;
use sqlx::{FromRow, PgPool};

use crate::auth::AuthRepo;
use crate::error::DbError;
use crate::forum::{RecentPostRecord, TopicRecord};

#[derive(Debug, Clone, FromRow)]
pub struct MemberSummaryRecord {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub group_name: String,
    pub badge_color: Option<String>,
    pub is_staff: bool,
    pub is_admin: bool,
    pub has_uploaded_avatar: bool,
    pub avatar_url: Option<String>,
    pub post_count: i32,
    pub topic_count: i32,
    pub custom_title: String,
    pub last_active_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

pub const USER_SELECT_COLS: &str =
    "id, username, display_name, email, password_hash, password_scheme,
    status, primary_group_id, post_count, topic_count, custom_title,
    signature_raw, signature_format, signature_html_cache,
    avatar_attachment_id, avatar_url, theme_id, color_scheme, timezone,
    default_post_format, composer_mode, live_updates_mode, desktop_notifications, posts_per_page, hide_signatures, hide_avatars, hide_online, is_bot,
    read_cutoff_post_id, last_login_at, last_active_at, created_at";

#[derive(Debug, Clone, FromRow)]
pub struct UserRecord {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub email: String,
    pub password_hash: String,
    pub password_scheme: String,
    pub status: String,
    pub primary_group_id: i64,
    pub post_count: i32,
    pub topic_count: i32,
    pub custom_title: String,
    pub signature_raw: String,
    pub signature_format: String,
    pub signature_html_cache: String,
    pub avatar_attachment_id: Option<i64>,
    pub avatar_url: Option<String>,
    pub theme_id: Option<String>,
    pub color_scheme: Option<String>,
    pub timezone: String,
    pub default_post_format: String,
    pub composer_mode: String,
    pub live_updates_mode: String,
    pub desktop_notifications: bool,
    pub posts_per_page: Option<i32>,
    pub hide_signatures: bool,
    pub hide_avatars: bool,
    pub hide_online: bool,
    pub is_bot: bool,
    pub read_cutoff_post_id: i64,
    pub last_login_at: Option<DateTime<Utc>>,
    pub last_active_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct UserGroupSummary {
    pub id: i64,
    pub name: String,
    pub badge_color: Option<String>,
    pub badge_icon: Option<String>,
    pub is_staff: bool,
    pub is_admin: bool,
}

impl UserRecord {
    #[must_use]
    pub fn user_id(&self) -> UserId {
        UserId(self.id)
    }

    #[must_use]
    pub fn read_cutoff(&self) -> PostId {
        PostId(self.read_cutoff_post_id)
    }

    #[must_use]
    pub fn account_status(&self) -> AccountStatus {
        match self.status.as_str() {
            "pending_email" => AccountStatus::PendingEmail,
            "pending_approval" => AccountStatus::PendingApproval,
            "active" => AccountStatus::Active,
            _ => AccountStatus::Deactivated,
        }
    }

    #[must_use]
    pub fn scheme(&self) -> PasswordScheme {
        match self.password_scheme.as_str() {
            "argon2id" => PasswordScheme::Argon2id,
            "smf_bcrypt" => PasswordScheme::SmfBcrypt,
            "smf_sha1" => PasswordScheme::SmfSha1,
            _ => PasswordScheme::Disabled,
        }
    }
}

#[derive(Debug, Clone)]
pub struct NewUserInput {
    pub username: String,
    pub display_name: String,
    pub email: String,
    pub password_hash: String,
    pub password_scheme: PasswordScheme,
    pub status: AccountStatus,
    pub primary_group_id: GroupId,
    pub default_post_format: BodyFormat,
    pub unread_lookback_days: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct SessionRecord {
    pub id: Vec<u8>,
    pub user_id: i64,
    pub csrf_secret: Vec<u8>,
    pub is_2fa_enrollment_only: bool,
    pub remember_me: bool,
    pub user_agent: String,
    pub last_seen_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub hard_expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AuthLockoutRecord {
    pub scope_key: String,
    pub failure_count: i32,
    pub first_failure_at: DateTime<Utc>,
    pub locked_until: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

pub struct UserRepo;

impl UserRepo {
    pub async fn create_user(pool: &PgPool, input: NewUserInput) -> Result<UserRecord, DbError> {
        let scheme_str = match input.password_scheme {
            PasswordScheme::Argon2id => "argon2id",
            PasswordScheme::SmfBcrypt => "smf_bcrypt",
            PasswordScheme::SmfSha1 => "smf_sha1",
            PasswordScheme::Disabled => "disabled",
        };
        let status_str = match input.status {
            AccountStatus::PendingEmail => "pending_email",
            AccountStatus::PendingApproval => "pending_approval",
            AccountStatus::Active => "active",
            AccountStatus::Deactivated => "deactivated",
        };
        let format_str = match input.default_post_format {
            BodyFormat::Markdown => "markdown",
            BodyFormat::SmfBbcode => "smf_bbcode",
        };

        // Initialize unread cutoff baseline per Spec #5 Section 4
        let read_cutoff_post_id: i64 = if input.unread_lookback_days <= 0 {
            sqlx::query_scalar(
                "SELECT COALESCE(MAX(id), 0) FROM posts WHERE deleted_at IS NULL AND is_approved = TRUE",
            )
            .fetch_one(pool)
            .await?
        } else {
            sqlx::query_scalar(
                "SELECT COALESCE(MAX(id), 0) FROM posts
                 WHERE deleted_at IS NULL AND is_approved = TRUE
                   AND created_at < NOW() - make_interval(days => $1)",
            )
            .bind(input.unread_lookback_days)
            .fetch_one(pool)
            .await?
        };

        let sql = format!(
            "INSERT INTO users (
                username, display_name, email, password_hash, password_scheme,
                password_updated_at, status, primary_group_id, default_post_format,
                read_cutoff_post_id
             )
             VALUES ($1, $2, $3, $4, $5, NOW(), $6, $7, $8, $9)
             RETURNING {USER_SELECT_COLS}"
        );
        let rec = sqlx::query_as::<_, UserRecord>(sqlx::AssertSqlSafe(sql))
            .bind(&input.username)
            .bind(&input.display_name)
            .bind(&input.email)
            .bind(&input.password_hash)
            .bind(scheme_str)
            .bind(status_str)
            .bind(input.primary_group_id.0)
            .bind(format_str)
            .bind(read_cutoff_post_id)
            .fetch_one(pool)
            .await?;

        Ok(rec)
    }

    pub async fn find_by_id(pool: &PgPool, id: UserId) -> Result<Option<UserRecord>, DbError> {
        let sql = format!("SELECT {USER_SELECT_COLS} FROM users WHERE id = $1");
        let rec = sqlx::query_as::<_, UserRecord>(sqlx::AssertSqlSafe(sql))
            .bind(id.0)
            .fetch_optional(pool)
            .await?;
        Ok(rec)
    }

    pub async fn find_by_username_or_email(
        pool: &PgPool,
        identifier: &str,
    ) -> Result<Option<UserRecord>, DbError> {
        let ident = identifier.trim();
        let sql = format!(
            "SELECT {USER_SELECT_COLS}
             FROM users
             WHERE LOWER(username) = LOWER($1) OR LOWER(email) = LOWER($1)
             LIMIT 1"
        );
        let rec = sqlx::query_as::<_, UserRecord>(sqlx::AssertSqlSafe(sql))
            .bind(ident)
            .fetch_optional(pool)
            .await?;
        Ok(rec)
    }

    pub async fn find_by_username_ci(
        pool: &PgPool,
        username: &str,
    ) -> Result<Option<UserRecord>, DbError> {
        let sql = format!(
            "SELECT {USER_SELECT_COLS}
             FROM users
             WHERE LOWER(username) = LOWER($1)
             LIMIT 1"
        );
        let rec = sqlx::query_as::<_, UserRecord>(sqlx::AssertSqlSafe(sql))
            .bind(username.trim())
            .fetch_optional(pool)
            .await?;
        Ok(rec)
    }

    pub async fn upgrade_password_hash(
        pool: &PgPool,
        user_id: UserId,
        new_hash: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE users
             SET password_hash = $2,
                 password_scheme = 'argon2id',
                 password_updated_at = NOW(),
                 updated_at = NOW()
             WHERE id = $1",
        )
        .bind(user_id.0)
        .bind(new_hash)
        .execute(pool)
        .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_session(
        pool: &PgPool,
        token_hash: &[u8],
        user_id: UserId,
        csrf_secret: &[u8],
        is_2fa_enrollment_only: bool,
        remember_me: bool,
        ip_addr: Option<IpNetwork>,
        user_agent: &str,
        expires_at: DateTime<Utc>,
        hard_expires_at: DateTime<Utc>,
    ) -> Result<SessionRecord, DbError> {
        let rec = sqlx::query_as::<_, SessionRecord>(
            "INSERT INTO sessions (
                id, user_id, csrf_secret, is_2fa_enrollment_only, remember_me,
                ip_addr, user_agent, expires_at, hard_expires_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             RETURNING id, user_id, csrf_secret, is_2fa_enrollment_only, remember_me,
                       user_agent, last_seen_at, expires_at, hard_expires_at",
        )
        .bind(token_hash)
        .bind(user_id.0)
        .bind(csrf_secret)
        .bind(is_2fa_enrollment_only)
        .bind(remember_me)
        .bind(ip_addr)
        .bind(user_agent)
        .bind(expires_at)
        .bind(hard_expires_at)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn get_active_session_by_hash(
        pool: &PgPool,
        token_hash: &[u8],
    ) -> Result<Option<SessionRecord>, DbError> {
        let rec = sqlx::query_as::<_, SessionRecord>(
            "SELECT id, user_id, csrf_secret, is_2fa_enrollment_only, remember_me,
                    user_agent, last_seen_at, expires_at, hard_expires_at
             FROM sessions
             WHERE id = $1 AND expires_at > NOW() AND hard_expires_at > NOW()",
        )
        .bind(token_hash)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn touch_session(
        pool: &PgPool,
        token_hash: &[u8],
        new_expires_at: DateTime<Utc>,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE sessions
             SET last_seen_at = NOW(),
                 expires_at = LEAST(hard_expires_at, $2)
             WHERE id = $1",
        )
        .bind(token_hash)
        .bind(new_expires_at)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn delete_session(pool: &PgPool, token_hash: &[u8]) -> Result<(), DbError> {
        sqlx::query("DELETE FROM sessions WHERE id = $1")
            .bind(token_hash)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn delete_user_sessions(pool: &PgPool, user_id: UserId) -> Result<u64, DbError> {
        let res = sqlx::query("DELETE FROM sessions WHERE user_id = $1")
            .bind(user_id.0)
            .execute(pool)
            .await?;
        Ok(res.rows_affected())
    }

    pub async fn list_user_sessions(
        pool: &PgPool,
        user_id: UserId,
    ) -> Result<Vec<SessionRecord>, DbError> {
        let rows = sqlx::query_as::<_, SessionRecord>(
            "SELECT id, user_id, csrf_secret, is_2fa_enrollment_only, remember_me,
                    user_agent, last_seen_at, expires_at, hard_expires_at
             FROM sessions
             WHERE user_id = $1 AND expires_at > NOW() AND hard_expires_at > NOW()
             ORDER BY last_seen_at DESC",
        )
        .bind(user_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn delete_other_sessions(
        pool: &PgPool,
        user_id: UserId,
        keep_session_hash: &[u8],
    ) -> Result<u64, DbError> {
        let res = sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND id <> $2")
            .bind(user_id.0)
            .bind(keep_session_hash)
            .execute(pool)
            .await?;
        Ok(res.rows_affected())
    }

    pub async fn delete_user_session_by_hash(
        pool: &PgPool,
        user_id: UserId,
        token_hash: &[u8],
    ) -> Result<u64, DbError> {
        let res = sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND id = $2")
            .bind(user_id.0)
            .bind(token_hash)
            .execute(pool)
            .await?;
        Ok(res.rows_affected())
    }

    pub async fn get_lockout(
        pool: &PgPool,
        scope_key: &str,
    ) -> Result<Option<AuthLockoutRecord>, DbError> {
        let rec = sqlx::query_as::<_, AuthLockoutRecord>(
            "SELECT scope_key, failure_count, first_failure_at, locked_until, updated_at
             FROM auth_lockouts
             WHERE scope_key = $1",
        )
        .bind(scope_key)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    /// Increments failure counter inside a window and sets `locked_until` once threshold is reached.
    pub async fn record_auth_failure(
        pool: &PgPool,
        scope_key: &str,
        window_seconds: i64,
        lockout_threshold: i32,
        lockout_seconds: i64,
    ) -> Result<AuthLockoutRecord, DbError> {
        let now = Utc::now();
        let window_cutoff = now - Duration::seconds(window_seconds.max(1));
        let lock_until_candidate = now + Duration::seconds(lockout_seconds.max(1));

        let rec = sqlx::query_as::<_, AuthLockoutRecord>(
            "INSERT INTO auth_lockouts (scope_key, failure_count, first_failure_at, locked_until, updated_at)
             VALUES (
                 $1,
                 1,
                 $2,
                 CASE WHEN 1 >= $4 THEN $5 ELSE NULL END,
                 $2
             )
             ON CONFLICT (scope_key) DO UPDATE
             SET failure_count = CASE
                     WHEN auth_lockouts.first_failure_at < $3 THEN 1
                     ELSE auth_lockouts.failure_count + 1
                 END,
                 first_failure_at = CASE
                     WHEN auth_lockouts.first_failure_at < $3 THEN $2
                     ELSE auth_lockouts.first_failure_at
                 END,
                 locked_until = CASE
                     WHEN (CASE WHEN auth_lockouts.first_failure_at < $3 THEN 1 ELSE auth_lockouts.failure_count + 1 END) >= $4
                         THEN GREATEST(COALESCE(auth_lockouts.locked_until, $5), $5)
                     ELSE NULL
                 END,
                 updated_at = $2
             RETURNING scope_key, failure_count, first_failure_at, locked_until, updated_at",
        )
        .bind(scope_key)
        .bind(now)
        .bind(window_cutoff)
        .bind(lockout_threshold.max(1))
        .bind(lock_until_candidate)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn clear_lockout(pool: &PgPool, scope_key: &str) -> Result<(), DbError> {
        sqlx::query("DELETE FROM auth_lockouts WHERE scope_key = $1")
            .bind(scope_key)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Atomically increments a sliding-window failure counter and applies an escalating lockout schedule.
    /// Schedule must be sorted ascending by threshold, e.g. `&[(5, 60), (8, 300), (12, 900), (16, 3600)]`.
    pub async fn record_escalating_lockout(
        pool: &PgPool,
        scope_key: &str,
        window_seconds: i64,
        schedule: &[(i32, i64)],
    ) -> Result<AuthLockoutRecord, DbError> {
        let mut tx = pool.begin().await?;
        let now = Utc::now();
        let window_cutoff = now - Duration::seconds(window_seconds.max(1));

        let existing: Option<(i32, DateTime<Utc>, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT failure_count, first_failure_at, locked_until
             FROM auth_lockouts
             WHERE scope_key = $1
             FOR UPDATE",
        )
        .bind(scope_key)
        .fetch_optional(&mut *tx)
        .await?;

        let (new_count, new_first, prev_locked_until) = match existing {
            Some((cnt, first_at, locked)) if first_at >= window_cutoff => {
                (cnt + 1, first_at, locked)
            }
            _ => (1, now, None),
        };

        let cooldown_secs = schedule
            .iter()
            .rev()
            .find(|(thresh, _)| new_count >= *thresh)
            .map(|(_, secs)| *secs);

        let new_locked_until = match cooldown_secs {
            Some(secs) => {
                let candidate = now + Duration::seconds(secs.max(1));
                Some(prev_locked_until.map_or(candidate, |prev| prev.max(candidate)))
            }
            None => prev_locked_until.filter(|exp| *exp > now),
        };

        let rec = sqlx::query_as::<_, AuthLockoutRecord>(
            "INSERT INTO auth_lockouts (scope_key, failure_count, first_failure_at, locked_until, updated_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (scope_key) DO UPDATE
             SET failure_count = EXCLUDED.failure_count,
                 first_failure_at = EXCLUDED.first_failure_at,
                 locked_until = EXCLUDED.locked_until,
                 updated_at = EXCLUDED.updated_at
             RETURNING scope_key, failure_count, first_failure_at, locked_until, updated_at",
        )
        .bind(scope_key)
        .bind(new_count)
        .bind(new_first)
        .bind(new_locked_until)
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(rec)
    }

    pub async fn update_last_login(pool: &PgPool, user_id: UserId) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE users SET last_login_at = NOW(), last_active_at = NOW(), updated_at = NOW() WHERE id = $1",
        )
        .bind(user_id.0)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn update_status(
        pool: &PgPool,
        user_id: UserId,
        status: AccountStatus,
    ) -> Result<(), DbError> {
        let status_str = match status {
            AccountStatus::PendingEmail => "pending_email",
            AccountStatus::PendingApproval => "pending_approval",
            AccountStatus::Active => "active",
            AccountStatus::Deactivated => "deactivated",
        };
        sqlx::query("UPDATE users SET status = $2, updated_at = NOW() WHERE id = $1")
            .bind(user_id.0)
            .bind(status_str)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Registers a user transactionally, optionally verifying & consuming an invite code.
    pub async fn create_registered_user(
        pool: &PgPool,
        input: NewUserInput,
        invite_code_hash: Option<&[u8]>,
    ) -> Result<UserRecord, DbError> {
        let mut tx = pool.begin().await?;

        let consumed = match invite_code_hash {
            Some(hash) => {
                let Some(inv) = AuthRepo::consume_invite_code_tx(&mut tx, hash).await? else {
                    return Err(DbError::InvalidInput(
                        "Invalid, expired, or exhausted invite code".to_string(),
                    ));
                };
                Some(inv)
            }
            None => None,
        };

        let scheme_str = match input.password_scheme {
            PasswordScheme::Argon2id => "argon2id",
            PasswordScheme::SmfBcrypt => "smf_bcrypt",
            PasswordScheme::SmfSha1 => "smf_sha1",
            PasswordScheme::Disabled => "disabled",
        };
        let status_str = match input.status {
            AccountStatus::PendingEmail => "pending_email",
            AccountStatus::PendingApproval => "pending_approval",
            AccountStatus::Active => "active",
            AccountStatus::Deactivated => "deactivated",
        };
        let format_str = match input.default_post_format {
            BodyFormat::Markdown => "markdown",
            BodyFormat::SmfBbcode => "smf_bbcode",
        };

        let read_cutoff_post_id: i64 = if input.unread_lookback_days <= 0 {
            sqlx::query_scalar(
                "SELECT COALESCE(MAX(id), 0) FROM posts WHERE deleted_at IS NULL AND is_approved = TRUE",
            )
            .fetch_one(&mut *tx)
            .await?
        } else {
            sqlx::query_scalar(
                "SELECT COALESCE(MAX(id), 0) FROM posts
                 WHERE deleted_at IS NULL AND is_approved = TRUE
                   AND created_at < NOW() - make_interval(days => $1)",
            )
            .bind(input.unread_lookback_days)
            .fetch_one(&mut *tx)
            .await?
        };

        let invited_by = consumed.as_ref().and_then(|c| c.created_by);
        let assign_group = consumed.as_ref().and_then(|c| c.assign_group_id);

        let insert_sql = format!(
            "INSERT INTO users (
                username, display_name, email, password_hash, password_scheme,
                password_updated_at, status, primary_group_id, default_post_format,
                read_cutoff_post_id, invited_by_user_id
             )
             VALUES ($1, $2, $3, $4, $5, NOW(), $6, $7, $8, $9, $10)
             RETURNING {USER_SELECT_COLS}"
        );
        let rec = sqlx::query_as::<_, UserRecord>(sqlx::AssertSqlSafe(insert_sql))
            .bind(&input.username)
            .bind(&input.display_name)
            .bind(&input.email)
            .bind(&input.password_hash)
            .bind(scheme_str)
            .bind(status_str)
            .bind(input.primary_group_id.0)
            .bind(format_str)
            .bind(read_cutoff_post_id)
            .bind(invited_by)
            .fetch_one(&mut *tx)
            .await?;

        if let Some(gid) = assign_group {
            sqlx::query(
                "INSERT INTO user_groups (user_id, group_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(rec.id)
            .bind(gid)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(rec)
    }

    pub async fn count_members(pool: &PgPool, search: Option<&str>) -> Result<i64, DbError> {
        Self::count_members_filtered(pool, search, false).await
    }

    pub async fn count_members_filtered(
        pool: &PgPool,
        search: Option<&str>,
        staff_only: bool,
    ) -> Result<i64, DbError> {
        let needle = search
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.to_ascii_lowercase()));

        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)
             FROM users u
             JOIN groups g ON g.id = u.primary_group_id
             WHERE u.status = 'active'
               AND ($1::text IS NULL OR LOWER(u.username) LIKE $1 OR LOWER(u.display_name) LIKE $1)
               AND (NOT $2 OR g.is_staff = TRUE OR g.is_admin = TRUE)",
        )
        .bind(&needle)
        .bind(staff_only)
        .fetch_one(pool)
        .await?;
        Ok(count)
    }

    pub async fn list_members(
        pool: &PgPool,
        search: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<MemberSummaryRecord>, DbError> {
        Self::list_members_filtered(pool, search, "posts", false, limit, offset).await
    }

    pub async fn list_members_filtered(
        pool: &PgPool,
        search: Option<&str>,
        sort: &str,
        staff_only: bool,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<MemberSummaryRecord>, DbError> {
        let needle = search
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.to_ascii_lowercase()));
        let order_sql = match sort {
            "joined" => "u.created_at DESC, u.id DESC",
            "name" => "LOWER(u.display_name) ASC, u.id ASC",
            "active" => "u.last_active_at DESC NULLS LAST, u.id ASC",
            _ => "u.post_count DESC, u.id ASC",
        };
        let sql = format!(
            "SELECT u.id, u.username, u.display_name, g.name AS group_name,
                    g.badge_color, g.is_staff, g.is_admin,
                    (u.avatar_attachment_id IS NOT NULL) AS has_uploaded_avatar,
                    u.avatar_url,
                    u.post_count, u.topic_count, u.custom_title,
                    u.last_active_at, u.created_at
             FROM users u
             JOIN groups g ON g.id = u.primary_group_id
             WHERE u.status = 'active'
               AND ($1::text IS NULL OR LOWER(u.username) LIKE $1 OR LOWER(u.display_name) LIKE $1)
               AND (NOT $2 OR g.is_staff = TRUE OR g.is_admin = TRUE)
             ORDER BY {order_sql}
             LIMIT $3 OFFSET $4"
        );

        let rows = sqlx::query_as::<_, MemberSummaryRecord>(sqlx::AssertSqlSafe(sql))
            .bind(&needle)
            .bind(staff_only)
            .bind(limit.clamp(1, 100))
            .bind(offset.max(0))
            .fetch_all(pool)
            .await?;
        Ok(rows)
    }

    pub async fn list_user_posts(
        pool: &PgPool,
        target_user_id: UserId,
        allowed_board_ids: &[BoardId],
        limit: i64,
        offset: i64,
    ) -> Result<Vec<RecentPostRecord>, DbError> {
        if allowed_board_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = allowed_board_ids.iter().map(|b| b.0).collect();

        let rows = sqlx::query_as::<_, RecentPostRecord>(
            "SELECT p.id AS post_id, p.topic_id, p.board_id, b.name AS board_name, b.slug AS board_slug,
                    t.title AS topic_title, t.slug AS topic_slug,
                    p.author_id, p.author_name_snapshot, p.body_html_cache, p.created_at
             FROM posts p
             JOIN topics t ON t.id = p.topic_id
             JOIN boards b ON b.id = p.board_id
             WHERE p.author_id = $1
               AND p.board_id = ANY($2)
               AND p.deleted_at IS NULL AND p.is_approved = TRUE
               AND t.deleted_at IS NULL AND t.is_approved = TRUE
             ORDER BY p.created_at DESC, p.id DESC
             LIMIT $3 OFFSET $4",
        )
        .bind(target_user_id.0)
        .bind(&ids)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn count_user_posts(
        pool: &PgPool,
        target_user_id: UserId,
        allowed_board_ids: &[BoardId],
    ) -> Result<i64, DbError> {
        if allowed_board_ids.is_empty() {
            return Ok(0);
        }
        let ids: Vec<i64> = allowed_board_ids.iter().map(|b| b.0).collect();
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::bigint
             FROM posts p
             JOIN topics t ON t.id = p.topic_id
             WHERE p.author_id = $1
               AND p.board_id = ANY($2)
               AND p.deleted_at IS NULL AND p.is_approved = TRUE
               AND t.deleted_at IS NULL AND t.is_approved = TRUE",
        )
        .bind(target_user_id.0)
        .bind(&ids)
        .fetch_one(pool)
        .await?;
        Ok(total)
    }

    pub async fn count_user_topics(
        pool: &PgPool,
        target_user_id: UserId,
        allowed_board_ids: &[BoardId],
    ) -> Result<i64, DbError> {
        if allowed_board_ids.is_empty() {
            return Ok(0);
        }
        let ids: Vec<i64> = allowed_board_ids.iter().map(|b| b.0).collect();
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::bigint
             FROM topics
             WHERE author_id = $1
               AND board_id = ANY($2)
               AND deleted_at IS NULL AND is_approved = TRUE",
        )
        .bind(target_user_id.0)
        .bind(&ids)
        .fetch_one(pool)
        .await?;
        Ok(total)
    }

    pub async fn list_user_topics(
        pool: &PgPool,
        target_user_id: UserId,
        allowed_board_ids: &[BoardId],
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TopicRecord>, DbError> {
        if allowed_board_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = allowed_board_ids.iter().map(|b| b.0).collect();

        let rows = sqlx::query_as::<_, TopicRecord>(
            "SELECT id, board_id, prefix_id, author_id, author_name_snapshot,
                    title, slug, is_sticky, is_locked, is_approved,
                    view_count, reply_count, first_post_id, last_post_id,
                    last_post_at, poll_id, deleted_at, created_at
             FROM topics
             WHERE author_id = $1
               AND board_id = ANY($2)
               AND deleted_at IS NULL AND is_approved = TRUE
             ORDER BY created_at DESC, id DESC
             LIMIT $3 OFFSET $4",
        )
        .bind(target_user_id.0)
        .bind(&ids)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        let _ = TopicId(0);
        Ok(rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_profile(
        pool: &PgPool,
        user_id: UserId,
        display_name: &str,
        custom_title: &str,
        signature_raw: &str,
        signature_format: BodyFormat,
        signature_html_cache: &str,
        avatar_attachment_id: Option<i64>,
        avatar_url: Option<&str>,
    ) -> Result<(), DbError> {
        let sig_fmt = match signature_format {
            BodyFormat::Markdown => "markdown",
            BodyFormat::SmfBbcode => "smf_bbcode",
        };
        let mut tx = pool.begin().await?;
        sqlx::query(
            "UPDATE users
             SET display_name = $2,
                 custom_title = $3,
                 signature_raw = $4,
                 signature_format = $5,
                 signature_html_cache = $6,
                 avatar_attachment_id = $7,
                 avatar_url = $8,
                 updated_at = NOW()
             WHERE id = $1",
        )
        .bind(user_id.0)
        .bind(display_name)
        .bind(custom_title)
        .bind(signature_raw)
        .bind(sig_fmt)
        .bind(signature_html_cache)
        .bind(avatar_attachment_id)
        .bind(avatar_url)
        .execute(&mut *tx)
        .await?;
        if !display_name.trim().is_empty() {
            sqlx::query("UPDATE topics SET author_name_snapshot = $2 WHERE author_id = $1")
                .bind(user_id.0)
                .bind(display_name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE posts SET author_name_snapshot = $2 WHERE author_id = $1")
                .bind(user_id.0)
                .bind(display_name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE staff_notes SET author_name_snapshot = $2 WHERE author_id = $1")
                .bind(user_id.0)
                .bind(display_name)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_preferences(
        pool: &PgPool,
        user_id: UserId,
        theme_id: Option<&str>,
        color_scheme: Option<&str>,
        timezone: &str,
        default_post_format: BodyFormat,
        composer_mode: &str,
        live_updates_mode: &str,
        desktop_notifications: bool,
        posts_per_page: Option<i32>,
        hide_signatures: bool,
        hide_avatars: bool,
        hide_online: bool,
    ) -> Result<(), DbError> {
        let fmt_str = match default_post_format {
            BodyFormat::Markdown => "markdown",
            BodyFormat::SmfBbcode => "smf_bbcode",
        };
        let mode_str = if composer_mode == "source" {
            "source"
        } else {
            "visual"
        };
        let live_mode_str = match live_updates_mode {
            "off" => "off",
            "auto" => "auto",
            _ => "banner",
        };
        let clamped_ppp = posts_per_page.map(|n| n.clamp(5, 100));
        sqlx::query(
            "UPDATE users
             SET theme_id = $2,
                 color_scheme = $3,
                 timezone = $4,
                 default_post_format = $5,
                 composer_mode = $6,
                 live_updates_mode = $7,
                 desktop_notifications = $8,
                 posts_per_page = $9,
                 hide_signatures = $10,
                 hide_avatars = $11,
                 hide_online = $12,
                 updated_at = NOW()
             WHERE id = $1",
        )
        .bind(user_id.0)
        .bind(theme_id)
        .bind(color_scheme)
        .bind(timezone)
        .bind(fmt_str)
        .bind(mode_str)
        .bind(live_mode_str)
        .bind(desktop_notifications)
        .bind(clamped_ppp)
        .bind(hide_signatures)
        .bind(hide_avatars)
        .bind(hide_online)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn update_email(
        pool: &PgPool,
        user_id: UserId,
        new_email: &str,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE users SET email = $2, updated_at = NOW() WHERE id = $1")
            .bind(user_id.0)
            .bind(new_email.trim())
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn list_user_groups_with_names(
        pool: &PgPool,
        user_id: UserId,
        primary_group_id: GroupId,
    ) -> Result<Vec<UserGroupSummary>, DbError> {
        let rows = sqlx::query_as::<_, UserGroupSummary>(
            "SELECT DISTINCT g.id, g.name, g.badge_color, g.badge_icon, g.is_staff, g.is_admin, g.sort_order
             FROM groups g
             LEFT JOIN user_groups ug ON ug.group_id = g.id AND ug.user_id = $1
             WHERE g.id = $2 OR ug.user_id IS NOT NULL
             ORDER BY g.sort_order DESC, g.id ASC",
        )
        .bind(user_id.0)
        .bind(primary_group_id.0)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }
}
