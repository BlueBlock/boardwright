//! PostgreSQL repository for Admin Panel operations (groups, permissions, boards, users, invites, smileys).

use bw_core::types::{BoardId, CategoryId, GroupId, UserId};
use chrono::{DateTime, Duration, Utc};
use rand::RngCore as _;
use rand::rngs::OsRng;
use sha2::{Digest as _, Sha256};
use sqlx::{FromRow, PgPool};

use crate::error::DbError;

#[derive(Debug, Clone, FromRow)]
pub struct AdminDashboardCounts {
    pub total_users: i64,
    pub total_topics: i64,
    pub total_posts: i64,
    pub total_boards: i64,
    pub total_categories: i64,
    pub open_reports: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct GroupRecord {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub badge_color: Option<String>,
    pub min_posts: Option<i32>,
    pub is_system: bool,
    pub is_staff: bool,
    pub is_admin: bool,
    pub require_2fa: bool,
    pub sort_order: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct PermissionProfileRecord {
    pub id: i64,
    pub name: String,
    pub is_system: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct AdminUserRow {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub email: String,
    pub status: String,
    pub primary_group_id: i64,
    pub primary_group_name: String,
    pub is_bot: bool,
    pub post_count: i32,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct InviteCodeRow {
    pub id: i64,
    pub code_hint: String,
    pub creator_name: Option<String>,
    pub assign_group_name: Option<String>,
    pub max_uses: Option<i32>,
    pub uses_count: i32,
    pub expires_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct SmileyRecord {
    pub id: i64,
    pub code: String,
    pub filename: String,
    pub description: String,
    pub sort_order: i32,
    pub show_in_toolbar: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct BoardModEntry {
    pub board_id: i64,
    pub user_id: i64,
    pub username: String,
    pub display_name: String,
}

pub struct AdminRepo;

impl AdminRepo {
    pub async fn dashboard_counts(pool: &PgPool) -> Result<AdminDashboardCounts, DbError> {
        let rec = sqlx::query_as::<_, AdminDashboardCounts>(
            "SELECT
                (SELECT COUNT(*) FROM users) AS total_users,
                (SELECT COUNT(*) FROM topics WHERE deleted_at IS NULL) AS total_topics,
                (SELECT COUNT(*) FROM posts WHERE deleted_at IS NULL) AS total_posts,
                (SELECT COUNT(*) FROM boards) AS total_boards,
                (SELECT COUNT(*) FROM categories) AS total_categories,
                (SELECT COUNT(*) FROM reports WHERE status = 'open') AS open_reports",
        )
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn list_groups(pool: &PgPool) -> Result<Vec<GroupRecord>, DbError> {
        let rows = sqlx::query_as::<_, GroupRecord>(
            "SELECT id, name, description, badge_color, min_posts, is_system,
                    is_staff, is_admin, require_2fa, sort_order
             FROM groups
             ORDER BY sort_order DESC, id ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_group(
        pool: &PgPool,
        name: &str,
        description: &str,
        badge_color: Option<&str>,
        min_posts: Option<i32>,
        is_staff: bool,
        is_admin: bool,
        require_2fa: bool,
        sort_order: i32,
    ) -> Result<GroupRecord, DbError> {
        let clean = name.trim();
        if clean.is_empty() {
            return Err(DbError::InvalidInput(
                "Group name cannot be empty.".to_string(),
            ));
        }
        let rec = sqlx::query_as::<_, GroupRecord>(
            "INSERT INTO groups (name, description, badge_color, min_posts, is_system, is_staff, is_admin, require_2fa, sort_order)
             VALUES ($1, $2, $3, $4, FALSE, $5, $6, $7, $8)
             RETURNING id, name, description, badge_color, min_posts, is_system, is_staff, is_admin, require_2fa, sort_order",
        )
        .bind(clean)
        .bind(description.trim())
        .bind(badge_color.map(str::trim).filter(|s| !s.is_empty()))
        .bind(min_posts)
        .bind(is_staff)
        .bind(is_admin)
        .bind(require_2fa)
        .bind(sort_order)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn delete_group(pool: &PgPool, group_id: GroupId) -> Result<(), DbError> {
        let is_sys: Option<bool> = sqlx::query_scalar("SELECT is_system FROM groups WHERE id = $1")
            .bind(group_id.0)
            .fetch_optional(pool)
            .await?;
        match is_sys {
            None => return Err(DbError::NotFound("Group not found".to_string())),
            Some(true) => {
                return Err(DbError::InvalidInput(
                    "System groups cannot be deleted.".to_string(),
                ));
            }
            Some(false) => {}
        }
        sqlx::query("DELETE FROM groups WHERE id = $1 AND is_system = FALSE")
            .bind(group_id.0)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn list_permission_profiles(
        pool: &PgPool,
    ) -> Result<Vec<PermissionProfileRecord>, DbError> {
        let rows = sqlx::query_as::<_, PermissionProfileRecord>(
            "SELECT id, name, is_system FROM permission_profiles ORDER BY id ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn create_permission_profile(
        pool: &PgPool,
        name: &str,
    ) -> Result<PermissionProfileRecord, DbError> {
        let clean = name.trim();
        if clean.is_empty() {
            return Err(DbError::InvalidInput(
                "Permission profile name cannot be empty.".to_string(),
            ));
        }
        let rec = sqlx::query_as::<_, PermissionProfileRecord>(
            "INSERT INTO permission_profiles (name, is_system)
             VALUES ($1, FALSE)
             RETURNING id, name, is_system",
        )
        .bind(clean)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn set_global_permission(
        pool: &PgPool,
        group_id: GroupId,
        permission_key: &str,
        effect: &str,
    ) -> Result<(), DbError> {
        let key = permission_key.trim();
        if effect == "inherit" || effect.is_empty() {
            sqlx::query(
                "DELETE FROM global_permissions WHERE group_id = $1 AND permission_key = $2",
            )
            .bind(group_id.0)
            .bind(key)
            .execute(pool)
            .await?;
        } else if effect == "allow" || effect == "deny" {
            sqlx::query(
                "INSERT INTO global_permissions (group_id, permission_key, effect)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (group_id, permission_key) DO UPDATE SET effect = EXCLUDED.effect",
            )
            .bind(group_id.0)
            .bind(key)
            .bind(effect)
            .execute(pool)
            .await?;
        } else {
            return Err(DbError::InvalidInput(
                "Invalid permission effect.".to_string(),
            ));
        }
        Ok(())
    }

    pub async fn set_board_permission(
        pool: &PgPool,
        profile_id: i64,
        group_id: GroupId,
        permission_key: &str,
        effect: &str,
    ) -> Result<(), DbError> {
        let key = permission_key.trim();
        if effect == "inherit" || effect.is_empty() {
            sqlx::query(
                "DELETE FROM board_permissions
                 WHERE profile_id = $1 AND group_id = $2 AND permission_key = $3",
            )
            .bind(profile_id)
            .bind(group_id.0)
            .bind(key)
            .execute(pool)
            .await?;
        } else if effect == "allow" || effect == "deny" {
            sqlx::query(
                "INSERT INTO board_permissions (profile_id, group_id, permission_key, effect)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (profile_id, group_id, permission_key) DO UPDATE SET effect = EXCLUDED.effect",
            )
            .bind(profile_id)
            .bind(group_id.0)
            .bind(key)
            .bind(effect)
            .execute(pool)
            .await?;
        } else {
            return Err(DbError::InvalidInput(
                "Invalid permission effect.".to_string(),
            ));
        }
        Ok(())
    }

    pub async fn update_category(
        pool: &PgPool,
        category_id: CategoryId,
        name: &str,
        sort_order: i32,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE categories SET name = $2, sort_order = $3 WHERE id = $1")
            .bind(category_id.0)
            .bind(name.trim())
            .bind(sort_order)
            .execute(pool)
            .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_board(
        pool: &PgPool,
        board_id: BoardId,
        name: &str,
        description: &str,
        permission_profile_id: i64,
        sort_order: i32,
        count_posts: bool,
        require_prefix: bool,
        is_recycle_bin: bool,
        redirect_url: Option<&str>,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE boards
             SET name = $2, description = $3, permission_profile_id = $4, sort_order = $5,
                 count_posts = $6, require_prefix = $7, is_recycle_bin = $8, redirect_url = $9
             WHERE id = $1",
        )
        .bind(board_id.0)
        .bind(name.trim())
        .bind(description.trim())
        .bind(permission_profile_id)
        .bind(sort_order)
        .bind(count_posts)
        .bind(require_prefix)
        .bind(is_recycle_bin)
        .bind(redirect_url.map(str::trim).filter(|s| !s.is_empty()))
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn update_board_theme_override(
        pool: &PgPool,
        board_id: BoardId,
        override_theme_id: Option<&str>,
        lock_override_theme: bool,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE boards SET override_theme_id = $2, lock_override_theme = $3 WHERE id = $1",
        )
        .bind(board_id.0)
        .bind(override_theme_id.map(str::trim).filter(|s| !s.is_empty()))
        .bind(lock_override_theme)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn list_board_moderators(pool: &PgPool) -> Result<Vec<BoardModEntry>, DbError> {
        let rows = sqlx::query_as::<_, BoardModEntry>(
            "SELECT bm.board_id, bm.user_id, u.username, u.display_name
             FROM board_moderators bm
             JOIN users u ON u.id = bm.user_id
             ORDER BY bm.board_id ASC, u.display_name ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn add_board_moderator(
        pool: &PgPool,
        board_id: BoardId,
        user_id: UserId,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO board_moderators (board_id, user_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(board_id.0)
        .bind(user_id.0)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn remove_board_moderator(
        pool: &PgPool,
        board_id: BoardId,
        user_id: UserId,
    ) -> Result<(), DbError> {
        sqlx::query("DELETE FROM board_moderators WHERE board_id = $1 AND user_id = $2")
            .bind(board_id.0)
            .bind(user_id.0)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn list_users_admin(
        pool: &PgPool,
        search: Option<&str>,
        limit: i64,
    ) -> Result<Vec<AdminUserRow>, DbError> {
        let needle = search
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.to_ascii_lowercase()));
        let rows = sqlx::query_as::<_, AdminUserRow>(
            "SELECT u.id, u.username, u.display_name, u.email, u.status,
                    u.primary_group_id, g.name AS primary_group_name,
                    u.is_bot, u.post_count, u.created_at
             FROM users u
             JOIN groups g ON g.id = u.primary_group_id
             WHERE ($1::text IS NULL OR LOWER(u.username) LIKE $1 OR LOWER(u.display_name) LIKE $1 OR LOWER(u.email) LIKE $1)
             ORDER BY u.id DESC
             LIMIT $2",
        )
        .bind(&needle)
        .bind(limit.clamp(1, 200))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn set_user_is_bot(
        pool: &PgPool,
        user_id: UserId,
        is_bot: bool,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE users SET is_bot = $2, updated_at = NOW() WHERE id = $1")
            .bind(user_id.0)
            .bind(is_bot)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn admin_update_user(
        pool: &PgPool,
        user_id: UserId,
        status: &str,
        primary_group_id: GroupId,
        secondary_group_ids: &[GroupId],
        display_name: Option<&str>,
        is_bot: Option<bool>,
    ) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        let trimmed_name = display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(64).collect::<String>());
        sqlx::query(
            "UPDATE users
             SET status = $2,
                 primary_group_id = $3,
                 display_name = COALESCE($4, display_name),
                 is_bot = COALESCE($5, is_bot),
                 updated_at = NOW()
             WHERE id = $1",
        )
        .bind(user_id.0)
        .bind(status)
        .bind(primary_group_id.0)
        .bind(trimmed_name.as_deref())
        .bind(is_bot)
        .execute(&mut *tx)
        .await?;

        if let Some(ref new_name) = trimmed_name {
            sqlx::query("UPDATE topics SET author_name_snapshot = $2 WHERE author_id = $1")
                .bind(user_id.0)
                .bind(new_name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE posts SET author_name_snapshot = $2 WHERE author_id = $1")
                .bind(user_id.0)
                .bind(new_name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE staff_notes SET author_name_snapshot = $2 WHERE author_id = $1")
                .bind(user_id.0)
                .bind(new_name)
                .execute(&mut *tx)
                .await?;
        }

        sqlx::query("DELETE FROM user_groups WHERE user_id = $1")
            .bind(user_id.0)
            .execute(&mut *tx)
            .await?;
        for &gid in secondary_group_ids {
            if gid != primary_group_id {
                sqlx::query(
                    "INSERT INTO user_groups (user_id, group_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
                )
                .bind(user_id.0)
                .bind(gid.0)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn admin_reset_user_2fa(pool: &PgPool, user_id: UserId) -> Result<(), DbError> {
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
        sqlx::query("DELETE FROM sessions WHERE user_id = $1")
            .bind(user_id.0)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn list_invite_codes(pool: &PgPool) -> Result<Vec<InviteCodeRow>, DbError> {
        let rows = sqlx::query_as::<_, InviteCodeRow>(
            "SELECT ic.id, ic.code_hint, u.display_name AS creator_name,
                    g.name AS assign_group_name, ic.max_uses, ic.uses_count,
                    ic.expires_at, ic.revoked_at, ic.created_at
             FROM invite_codes ic
             LEFT JOIN users u ON u.id = ic.created_by
             LEFT JOIN groups g ON g.id = ic.assign_group_id
             ORDER BY ic.created_at DESC, ic.id DESC
             LIMIT 100",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn create_invite_code(
        pool: &PgPool,
        created_by: UserId,
        assign_group_id: Option<GroupId>,
        max_uses: Option<i32>,
        expires_in_days: Option<i64>,
    ) -> Result<(i64, String), DbError> {
        let mut raw_bytes = [0u8; 16];
        OsRng.fill_bytes(&mut raw_bytes);
        let raw_code = format!("inv_{}", hex::encode(raw_bytes));
        let hint: String = raw_code.chars().take(10).collect();

        let mut hasher = Sha256::new();
        hasher.update(raw_code.as_bytes());
        let hash = hasher.finalize().to_vec();

        let expires_at = expires_in_days
            .filter(|&d| d > 0)
            .map(|d| Utc::now() + Duration::days(d.min(3650)));

        let id: i64 = sqlx::query_scalar(
            "INSERT INTO invite_codes (code_hash, code_hint, created_by, assign_group_id, max_uses, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6)
             RETURNING id",
        )
        .bind(hash)
        .bind(&hint)
        .bind(created_by.0)
        .bind(assign_group_id.map(|g| g.0))
        .bind(max_uses.filter(|&m| m > 0))
        .bind(expires_at)
        .fetch_one(pool)
        .await?;

        Ok((id, raw_code))
    }

    pub async fn revoke_invite_code(pool: &PgPool, invite_id: i64) -> Result<(), DbError> {
        sqlx::query("UPDATE invite_codes SET revoked_at = NOW() WHERE id = $1")
            .bind(invite_id)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn list_smileys(pool: &PgPool) -> Result<Vec<SmileyRecord>, DbError> {
        let rows = sqlx::query_as::<_, SmileyRecord>(
            "SELECT id, code, filename, description, sort_order, show_in_toolbar
             FROM smileys
             ORDER BY sort_order ASC, id ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn create_smiley(
        pool: &PgPool,
        code: &str,
        filename: &str,
        description: &str,
        sort_order: i32,
        show_in_toolbar: bool,
    ) -> Result<SmileyRecord, DbError> {
        let clean_code = code.trim();
        let clean_file = filename.trim();
        if clean_code.is_empty() || clean_file.is_empty() {
            return Err(DbError::InvalidInput(
                "Smiley code and filename cannot be empty.".to_string(),
            ));
        }
        let rec = sqlx::query_as::<_, SmileyRecord>(
            "INSERT INTO smileys (code, filename, description, sort_order, show_in_toolbar)
             VALUES ($1, $2, $3, $4, $5)
             RETURNING id, code, filename, description, sort_order, show_in_toolbar",
        )
        .bind(clean_code)
        .bind(clean_file)
        .bind(description.trim())
        .bind(sort_order)
        .bind(show_in_toolbar)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn delete_smiley(pool: &PgPool, smiley_id: i64) -> Result<(), DbError> {
        sqlx::query("DELETE FROM smileys WHERE id = $1")
            .bind(smiley_id)
            .execute(pool)
            .await?;
        Ok(())
    }
}
