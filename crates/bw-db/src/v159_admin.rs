//! Phase 1 (`v1.5.9`) Admin CRUD, Control Tower Diagnostics, Registration Q&A,
//! and PostgreSQL-backed Scheduled Maintenance Tasks (`BP-045`–`BP-050`).

use std::collections::{HashMap, HashSet};

use bw_core::types::{BoardId, CategoryId, GroupId, UserId};
use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};

use crate::error::DbError;

#[derive(Debug, Clone, FromRow)]
pub struct RegistrationQaChallenge {
    pub id: i64,
    pub question: String,
    pub accepted_answers: String,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ScheduledTaskRecord {
    pub task_key: String,
    pub display_name: String,
    pub description: String,
    pub enabled: bool,
    pub interval_seconds: i32,
    pub last_run_at: Option<DateTime<Utc>>,
    pub last_duration_ms: Option<i64>,
    pub last_status: String,
    pub last_error: String,
    pub next_run_at: DateTime<Utc>,
    pub locked_at: Option<DateTime<Utc>>,
    pub locked_by: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct TableHealthRow {
    pub table_name: String,
    pub total_bytes: i64,
    pub index_bytes: i64,
    pub live_tuples: i64,
    pub dead_tuples: i64,
    pub last_autovacuum: Option<DateTime<Utc>>,
    pub last_autoanalyze: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct DbHealthSnapshot {
    pub pg_version: String,
    pub total_bytes: i64,
    pub pool_size: u32,
    pub pool_idle: usize,
    pub tables: Vec<TableHealthRow>,
}

#[derive(Debug, Clone, Default)]
pub struct StorageBreakdown {
    pub attachments_count: i64,
    pub attachments_bytes: i64,
    pub avatars_count: i64,
    pub mirrored_images_count: i64,
    pub mirrored_images_bytes: i64,
    pub embed_thumbnails_count: i64,
    pub embed_thumbnails_bytes: i64,
    pub exports_count: i64,
    pub exports_bytes: i64,
    pub smileys_count: i64,
    pub gifs_count: i64,
}

#[derive(Debug, Clone, FromRow, Default)]
pub struct ActionNeededCounts {
    pub pending_users: i64,
    pub open_reports: i64,
    pub unapproved_items: i64,
    pub dead_jobs: i64,
    pub quarantined_plugins: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct AdminUserDetailRow {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub email: String,
    pub status: String,
    pub primary_group_id: i64,
    pub primary_group_name: String,
    pub is_bot: bool,
    pub post_count: i32,
    pub totp_enabled: bool,
    pub passkey_count: i64,
    pub last_active_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AuditSnippetRow {
    pub id: i64,
    pub actor_name_snapshot: String,
    pub action: String,
    pub target_type: String,
    pub target_id: Option<i64>,
    pub created_at: DateTime<Utc>,
}

pub struct AdminControlRepo;

impl AdminControlRepo {
    // -----------------------------------------------------------------------
    // Categories & Boards CRUD (BP-045 / BP-046)
    // -----------------------------------------------------------------------

    pub async fn update_category(
        pool: &PgPool,
        category_id: CategoryId,
        name: &str,
        slug: &str,
        sort_order: i32,
    ) -> Result<(), DbError> {
        let clean = name.trim();
        if clean.is_empty() {
            return Err(DbError::InvalidInput(
                "Category name cannot be empty.".to_string(),
            ));
        }
        let res = sqlx::query(
            "UPDATE categories SET name = $2, slug = $3, sort_order = $4 WHERE id = $1",
        )
        .bind(category_id.0)
        .bind(clean)
        .bind(slug.trim())
        .bind(sort_order)
        .execute(pool)
        .await?;
        if res.rows_affected() == 0 {
            return Err(DbError::NotFound("Category not found.".to_string()));
        }
        Ok(())
    }

    pub async fn delete_category(pool: &PgPool, category_id: CategoryId) -> Result<(), DbError> {
        let board_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM boards WHERE category_id = $1")
                .bind(category_id.0)
                .fetch_one(pool)
                .await?;
        if board_count > 0 {
            return Err(DbError::InvalidInput(format!(
                "Cannot delete category while {board_count} board(s) still belong to it. Move or delete those boards first."
            )));
        }
        sqlx::query("DELETE FROM categories WHERE id = $1")
            .bind(category_id.0)
            .execute(pool)
            .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_board_full(
        pool: &PgPool,
        category_id: CategoryId,
        parent_board_id: Option<BoardId>,
        permission_profile_id: i64,
        name: &str,
        slug: &str,
        description: &str,
        sort_order: i32,
        count_posts: bool,
        redirect_url: Option<&str>,
    ) -> Result<i64, DbError> {
        let clean = name.trim();
        if clean.is_empty() {
            return Err(DbError::InvalidInput(
                "Board name cannot be empty.".to_string(),
            ));
        }
        let clean_redirect = normalize_optional_redirect_url(redirect_url)?;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO boards (
                category_id, parent_board_id, permission_profile_id, name, slug, description,
                sort_order, count_posts, redirect_url
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             RETURNING id",
        )
        .bind(category_id.0)
        .bind(parent_board_id.map(|b| b.0))
        .bind(permission_profile_id)
        .bind(clean)
        .bind(slug.trim())
        .bind(description.trim())
        .bind(sort_order)
        .bind(count_posts)
        .bind(clean_redirect)
        .fetch_one(pool)
        .await?;
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_board_full(
        pool: &PgPool,
        board_id: BoardId,
        category_id: CategoryId,
        parent_board_id: Option<BoardId>,
        permission_profile_id: i64,
        name: &str,
        description: &str,
        sort_order: i32,
        count_posts: bool,
        require_prefix: bool,
        is_recycle_bin: bool,
        redirect_url: Option<&str>,
    ) -> Result<(), DbError> {
        let clean = name.trim();
        if clean.is_empty() {
            return Err(DbError::InvalidInput(
                "Board name cannot be empty.".to_string(),
            ));
        }
        let clean_redirect = normalize_optional_redirect_url(redirect_url)?;

        // Cycle check on parent_board_id
        if let Some(pid) = parent_board_id {
            if pid == board_id {
                return Err(DbError::InvalidInput(
                    "A board cannot be its own parent.".to_string(),
                ));
            }
            let all_parents: HashMap<i64, Option<i64>> =
                sqlx::query_as::<_, (i64, Option<i64>)>("SELECT id, parent_board_id FROM boards")
                    .fetch_all(pool)
                    .await?
                    .into_iter()
                    .collect();
            let mut cur = Some(pid.0);
            let mut seen = HashSet::new();
            while let Some(node) = cur {
                if node == board_id.0 {
                    return Err(DbError::InvalidInput(
                        "Parent board assignment would create a cycle.".to_string(),
                    ));
                }
                if !seen.insert(node) {
                    break;
                }
                cur = all_parents.get(&node).copied().flatten();
            }
        }

        sqlx::query(
            "UPDATE boards
             SET category_id = $2, parent_board_id = $3, permission_profile_id = $4,
                 name = $5, description = $6, sort_order = $7, count_posts = $8,
                 require_prefix = $9, is_recycle_bin = $10, redirect_url = $11
             WHERE id = $1",
        )
        .bind(board_id.0)
        .bind(category_id.0)
        .bind(parent_board_id.map(|b| b.0))
        .bind(permission_profile_id)
        .bind(clean)
        .bind(description.trim())
        .bind(sort_order)
        .bind(count_posts)
        .bind(require_prefix)
        .bind(is_recycle_bin)
        .bind(clean_redirect)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn delete_board_safe(
        pool: &PgPool,
        board_id: BoardId,
        move_topics_to: Option<BoardId>,
    ) -> Result<u64, DbError> {
        let child_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM boards WHERE parent_board_id = $1")
                .bind(board_id.0)
                .fetch_one(pool)
                .await?;
        if child_count > 0 {
            return Err(DbError::InvalidInput(format!(
                "Cannot delete board while {child_count} sub-board(s) still inherit from it. Re-parent sub-boards first."
            )));
        }

        let topic_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM topics WHERE board_id = $1")
                .bind(board_id.0)
                .fetch_one(pool)
                .await?;
        if topic_count > 0 && move_topics_to.is_none() {
            return Err(DbError::InvalidInput(format!(
                "Board contains {topic_count} topic(s). Select a destination board to move topics before deleting."
            )));
        }
        if let Some(dest) = move_topics_to {
            if dest == board_id {
                return Err(DbError::InvalidInput(
                    "Destination board must be different from the board being deleted.".to_string(),
                ));
            }
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM boards WHERE id = $1)")
                    .bind(dest.0)
                    .fetch_one(pool)
                    .await?;
            if !exists {
                return Err(DbError::NotFound(
                    "Destination board not found.".to_string(),
                ));
            }
        }

        let mut tx = pool.begin().await?;
        let mut moved = 0u64;
        if let Some(dest) = move_topics_to
            && topic_count > 0
        {
            let r = sqlx::query("UPDATE topics SET board_id = $2 WHERE board_id = $1")
                .bind(board_id.0)
                .bind(dest.0)
                .execute(&mut *tx)
                .await?;
            moved = r.rows_affected();
            sqlx::query("UPDATE posts SET board_id = $2 WHERE board_id = $1")
                .bind(board_id.0)
                .bind(dest.0)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE boards
                 SET topic_count = (SELECT COUNT(*)::int FROM topics WHERE board_id = $1 AND deleted_at IS NULL AND is_approved = TRUE),
                     post_count = (SELECT COUNT(*)::int FROM posts WHERE board_id = $1 AND deleted_at IS NULL AND is_approved = TRUE),
                     last_post_id = (SELECT id FROM posts WHERE board_id = $1 AND deleted_at IS NULL AND is_approved = TRUE ORDER BY created_at DESC, id DESC LIMIT 1)
                 WHERE id = $1",
            )
            .bind(dest.0)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("DELETE FROM boards WHERE id = $1")
            .bind(board_id.0)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(moved)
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

    pub async fn list_board_prefix_map(pool: &PgPool) -> Result<HashMap<i64, Vec<i64>>, DbError> {
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT board_id, prefix_id FROM board_topic_prefixes ORDER BY board_id, prefix_id",
        )
        .fetch_all(pool)
        .await?;
        let mut map: HashMap<i64, Vec<i64>> = HashMap::new();
        for (bid, pid) in rows {
            map.entry(bid).or_default().push(pid);
        }
        Ok(map)
    }

    // -----------------------------------------------------------------------
    // Groups, Permission Profiles & Batch Matrix (BP-046)
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub async fn update_group(
        pool: &PgPool,
        group_id: GroupId,
        name: &str,
        description: &str,
        badge_color: Option<&str>,
        min_posts: Option<i32>,
        is_staff: bool,
        is_admin: bool,
        require_2fa: bool,
        sort_order: i32,
    ) -> Result<(), DbError> {
        let clean = name.trim();
        if clean.is_empty() {
            return Err(DbError::InvalidInput(
                "Group name cannot be empty.".to_string(),
            ));
        }
        let is_system: Option<bool> =
            sqlx::query_scalar("SELECT is_system FROM groups WHERE id = $1")
                .bind(group_id.0)
                .fetch_optional(pool)
                .await?;
        let Some(sys) = is_system else {
            return Err(DbError::NotFound("Group not found.".to_string()));
        };
        if sys {
            // Preserve system group privilege invariants (Administrators stays admin, Guests stays non-admin)
            sqlx::query(
                "UPDATE groups
                 SET name = $2, description = $3, badge_color = $4, require_2fa = $5, sort_order = $6
                 WHERE id = $1",
            )
            .bind(group_id.0)
            .bind(clean)
            .bind(description.trim())
            .bind(badge_color.map(str::trim).filter(|s| !s.is_empty()))
            .bind(require_2fa)
            .bind(sort_order)
            .execute(pool)
            .await?;
        } else {
            sqlx::query(
                "UPDATE groups
                 SET name = $2, description = $3, badge_color = $4, min_posts = $5,
                     is_staff = $6, is_admin = $7, require_2fa = $8, sort_order = $9
                 WHERE id = $1",
            )
            .bind(group_id.0)
            .bind(clean)
            .bind(description.trim())
            .bind(badge_color.map(str::trim).filter(|s| !s.is_empty()))
            .bind(min_posts)
            .bind(is_staff)
            .bind(is_admin)
            .bind(require_2fa)
            .bind(sort_order)
            .execute(pool)
            .await?;
        }
        Ok(())
    }

    pub async fn rename_permission_profile(
        pool: &PgPool,
        profile_id: i64,
        name: &str,
    ) -> Result<(), DbError> {
        let clean = name.trim();
        if clean.is_empty() {
            return Err(DbError::InvalidInput(
                "Permission profile name cannot be empty.".to_string(),
            ));
        }
        let r = sqlx::query("UPDATE permission_profiles SET name = $2 WHERE id = $1")
            .bind(profile_id)
            .bind(clean)
            .execute(pool)
            .await?;
        if r.rows_affected() == 0 {
            return Err(DbError::NotFound(
                "Permission profile not found.".to_string(),
            ));
        }
        Ok(())
    }

    pub async fn delete_permission_profile(pool: &PgPool, profile_id: i64) -> Result<(), DbError> {
        let is_sys: Option<bool> =
            sqlx::query_scalar("SELECT is_system FROM permission_profiles WHERE id = $1")
                .bind(profile_id)
                .fetch_optional(pool)
                .await?;
        match is_sys {
            None => {
                return Err(DbError::NotFound(
                    "Permission profile not found.".to_string(),
                ));
            }
            Some(true) => {
                return Err(DbError::InvalidInput(
                    "System permission profiles cannot be deleted.".to_string(),
                ));
            }
            Some(false) => {}
        }
        let in_use: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM boards WHERE permission_profile_id = $1")
                .bind(profile_id)
                .fetch_one(pool)
                .await?;
        if in_use > 0 {
            return Err(DbError::InvalidInput(format!(
                "Cannot delete profile still assigned to {in_use} board(s)."
            )));
        }
        sqlx::query("DELETE FROM permission_profiles WHERE id = $1 AND is_system = FALSE")
            .bind(profile_id)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn list_global_permission_map(
        pool: &PgPool,
    ) -> Result<HashMap<(i64, String), String>, DbError> {
        let rows: Vec<(i64, String, String)> =
            sqlx::query_as("SELECT group_id, permission_key, effect FROM global_permissions")
                .fetch_all(pool)
                .await?;
        Ok(rows.into_iter().map(|(g, k, e)| ((g, k), e)).collect())
    }

    pub async fn list_board_permission_map(
        pool: &PgPool,
        profile_id: i64,
    ) -> Result<HashMap<(i64, String), String>, DbError> {
        let rows: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT group_id, permission_key, effect FROM board_permissions WHERE profile_id = $1",
        )
        .bind(profile_id)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().map(|(g, k, e)| ((g, k), e)).collect())
    }

    // -----------------------------------------------------------------------
    // Users Admin Filters, Pagination, Secondary Groups, Force Logout (BP-046)
    // -----------------------------------------------------------------------

    pub async fn list_users_filtered(
        pool: &PgPool,
        query: Option<&str>,
        filter: &str,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<AdminUserDetailRow>, i64), DbError> {
        let pattern = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.to_ascii_lowercase()));

        let norm_filter = match filter {
            "pending" | "staff" | "bots" | "deactivated" => filter,
            _ => "all",
        };

        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)
             FROM users u
             JOIN groups g ON g.id = u.primary_group_id
             WHERE ($1::text IS NULL OR LOWER(u.username) LIKE $1 OR LOWER(u.display_name) LIKE $1 OR LOWER(u.email) LIKE $1)
               AND (
                    $2 = 'all'
                 OR ($2 = 'pending' AND u.status = 'pending_approval')
                 OR ($2 = 'staff' AND (g.is_staff = TRUE OR g.is_admin = TRUE))
                 OR ($2 = 'bots' AND u.is_bot = TRUE)
                 OR ($2 = 'deactivated' AND u.status IN ('banned', 'deactivated'))
               )",
        )
        .bind(pattern.as_deref())
        .bind(norm_filter)
        .fetch_one(pool)
        .await?;

        let rows = sqlx::query_as::<_, AdminUserDetailRow>(
            "SELECT u.id, u.username, u.display_name, u.email, u.status, u.primary_group_id,
                    g.name AS primary_group_name, u.is_bot, u.post_count,
                    COALESCE((SELECT ut.enabled FROM user_totp ut WHERE ut.user_id = u.id), FALSE) AS totp_enabled,
                    (SELECT COUNT(*) FROM user_passkeys up WHERE up.user_id = u.id) AS passkey_count,
                    u.last_active_at, u.created_at
             FROM users u
             JOIN groups g ON g.id = u.primary_group_id
             WHERE ($1::text IS NULL OR LOWER(u.username) LIKE $1 OR LOWER(u.display_name) LIKE $1 OR LOWER(u.email) LIKE $1)
               AND (
                    $2 = 'all'
                 OR ($2 = 'pending' AND u.status = 'pending_approval')
                 OR ($2 = 'staff' AND (g.is_staff = TRUE OR g.is_admin = TRUE))
                 OR ($2 = 'bots' AND u.is_bot = TRUE)
                 OR ($2 = 'deactivated' AND u.status IN ('banned', 'deactivated'))
               )
             ORDER BY u.id DESC
             LIMIT $3 OFFSET $4",
        )
        .bind(pattern.as_deref())
        .bind(norm_filter)
        .bind(limit.clamp(1, 200))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;

        Ok((rows, total))
    }

    pub async fn list_secondary_groups_for_users(
        pool: &PgPool,
        user_ids: &[i64],
    ) -> Result<HashMap<i64, Vec<i64>>, DbError> {
        if user_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT user_id, group_id FROM user_groups WHERE user_id = ANY($1) ORDER BY group_id",
        )
        .bind(user_ids)
        .fetch_all(pool)
        .await?;
        let mut map: HashMap<i64, Vec<i64>> = HashMap::new();
        for (uid, gid) in rows {
            map.entry(uid).or_default().push(gid);
        }
        Ok(map)
    }

    pub async fn set_user_secondary_groups(
        pool: &PgPool,
        user_id: UserId,
        group_ids: &[i64],
    ) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("DELETE FROM user_groups WHERE user_id = $1")
            .bind(user_id.0)
            .execute(&mut *tx)
            .await?;
        for &gid in group_ids {
            sqlx::query(
                "INSERT INTO user_groups (user_id, group_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(user_id.0)
            .bind(gid)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn force_logout_user(pool: &PgPool, user_id: UserId) -> Result<u64, DbError> {
        let r = sqlx::query("DELETE FROM sessions WHERE user_id = $1")
            .bind(user_id.0)
            .execute(pool)
            .await?;
        Ok(r.rows_affected())
    }

    // -----------------------------------------------------------------------
    // Prefixes, Reactions, Announcements edit/delete (BP-046)
    // -----------------------------------------------------------------------

    pub async fn update_topic_prefix(
        pool: &PgPool,
        prefix_id: i64,
        name: &str,
        css_class: &str,
        badge_color: Option<&str>,
        sort_order: i32,
    ) -> Result<(), DbError> {
        let clean = name.trim();
        if clean.is_empty() {
            return Err(DbError::InvalidInput(
                "Prefix name cannot be empty.".to_string(),
            ));
        }
        sqlx::query(
            "UPDATE topic_prefixes SET name = $2, css_class = $3, badge_color = $4, sort_order = $5 WHERE id = $1",
        )
        .bind(prefix_id)
        .bind(clean)
        .bind(css_class.trim())
        .bind(badge_color.map(str::trim).filter(|s| !s.is_empty()))
        .bind(sort_order)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn update_announcement(
        pool: &PgPool,
        id: i64,
        board_id: Option<i64>,
        title: &str,
        body_html: &str,
        variant: &str,
    ) -> Result<(), DbError> {
        let clean_title = title.trim();
        if clean_title.is_empty() {
            return Err(DbError::InvalidInput(
                "Announcement title cannot be empty.".to_string(),
            ));
        }
        let norm_var = match variant.trim() {
            "warning" => "warning",
            "success" => "success",
            _ => "info",
        };
        sqlx::query(
            "UPDATE announcements SET board_id = $2, title = $3, body_html = $4, variant = $5 WHERE id = $1",
        )
        .bind(id)
        .bind(board_id)
        .bind(clean_title)
        .bind(body_html)
        .bind(norm_var)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn delete_reaction_type(pool: &PgPool, reaction_key: &str) -> Result<(), DbError> {
        let _ = sqlx::query("DELETE FROM plg_reactions_types WHERE reaction_key = $1")
            .bind(reaction_key.trim())
            .execute(pool)
            .await;
        Ok(())
    }

    pub async fn toggle_reaction_type(
        pool: &PgPool,
        reaction_key: &str,
        is_enabled: bool,
    ) -> Result<(), DbError> {
        let _ =
            sqlx::query("UPDATE plg_reactions_types SET is_enabled = $2 WHERE reaction_key = $1")
                .bind(reaction_key.trim())
                .bind(is_enabled)
                .execute(pool)
                .await;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Registration Anti-Spam Q&A Challenges (BP-047)
    // -----------------------------------------------------------------------

    pub async fn list_qa_challenges(
        pool: &PgPool,
    ) -> Result<Vec<RegistrationQaChallenge>, DbError> {
        let rows = sqlx::query_as::<_, RegistrationQaChallenge>(
            "SELECT id, question, accepted_answers, is_active, created_at
             FROM registration_qa_challenges
             ORDER BY id ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn list_active_qa_challenges(
        pool: &PgPool,
    ) -> Result<Vec<RegistrationQaChallenge>, DbError> {
        let rows = sqlx::query_as::<_, RegistrationQaChallenge>(
            "SELECT id, question, accepted_answers, is_active, created_at
             FROM registration_qa_challenges
             WHERE is_active = TRUE
             ORDER BY id ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn create_qa_challenge(
        pool: &PgPool,
        question: &str,
        accepted_answers: &str,
    ) -> Result<RegistrationQaChallenge, DbError> {
        let q = question.trim();
        let a = accepted_answers.trim();
        if q.is_empty() || a.is_empty() {
            return Err(DbError::InvalidInput(
                "Q&A question and at least one accepted answer are required.".to_string(),
            ));
        }
        let rec = sqlx::query_as::<_, RegistrationQaChallenge>(
            "INSERT INTO registration_qa_challenges (question, accepted_answers, is_active)
             VALUES ($1, $2, TRUE)
             RETURNING id, question, accepted_answers, is_active, created_at",
        )
        .bind(q)
        .bind(a)
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn update_qa_challenge(
        pool: &PgPool,
        id: i64,
        question: &str,
        accepted_answers: &str,
        is_active: bool,
    ) -> Result<(), DbError> {
        let q = question.trim();
        let a = accepted_answers.trim();
        if q.is_empty() || a.is_empty() {
            return Err(DbError::InvalidInput(
                "Q&A question and accepted answers cannot be empty.".to_string(),
            ));
        }
        sqlx::query(
            "UPDATE registration_qa_challenges
             SET question = $2, accepted_answers = $3, is_active = $4
             WHERE id = $1",
        )
        .bind(id)
        .bind(q)
        .bind(a)
        .bind(is_active)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn delete_qa_challenge(pool: &PgPool, id: i64) -> Result<(), DbError> {
        sqlx::query("DELETE FROM registration_qa_challenges WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn verify_qa_answer(
        pool: &PgPool,
        challenge_id: i64,
        submitted: &str,
    ) -> Result<bool, DbError> {
        let row: Option<String> = sqlx::query_scalar(
            "SELECT accepted_answers FROM registration_qa_challenges WHERE id = $1 AND is_active = TRUE",
        )
        .bind(challenge_id)
        .fetch_optional(pool)
        .await?;
        let Some(raw) = row else {
            return Ok(false);
        };
        let norm_sub = submitted.trim().to_ascii_lowercase();
        if norm_sub.is_empty() {
            return Ok(false);
        }
        Ok(raw
            .split([',', '\n', ';'])
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .any(|ans| ans == norm_sub))
    }

    // -----------------------------------------------------------------------
    // Scheduled Tasks Registry (`FOR UPDATE SKIP LOCKED`) (BP-050)
    // -----------------------------------------------------------------------

    pub async fn list_scheduled_tasks(pool: &PgPool) -> Result<Vec<ScheduledTaskRecord>, DbError> {
        let rows = sqlx::query_as::<_, ScheduledTaskRecord>(
            "SELECT task_key, display_name, description, enabled, interval_seconds,
                    last_run_at, last_duration_ms, last_status, last_error,
                    next_run_at, locked_at, locked_by
             FROM scheduled_tasks
             ORDER BY interval_seconds ASC, task_key ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn update_scheduled_task(
        pool: &PgPool,
        task_key: &str,
        enabled: bool,
        interval_seconds: i32,
    ) -> Result<(), DbError> {
        let clamped = interval_seconds.clamp(30, 30 * 86_400);
        let r = sqlx::query(
            "UPDATE scheduled_tasks
             SET enabled = $2,
                 interval_seconds = $3,
                 next_run_at = LEAST(next_run_at, NOW() + make_interval(secs => $3::double precision)),
                 updated_at = NOW()
             WHERE task_key = $1",
        )
        .bind(task_key)
        .bind(enabled)
        .bind(clamped)
        .execute(pool)
        .await?;
        if r.rows_affected() == 0 {
            return Err(DbError::NotFound(format!(
                "Unknown scheduled task '{task_key}'"
            )));
        }
        Ok(())
    }

    /// Atomically claims the next due scheduled task via `FOR UPDATE SKIP LOCKED`
    /// so multi-instance deployments never execute the same task concurrently.
    pub async fn claim_due_scheduled_task(
        pool: &PgPool,
        worker_id: &str,
    ) -> Result<Option<ScheduledTaskRecord>, DbError> {
        let rec = sqlx::query_as::<_, ScheduledTaskRecord>(
            "WITH next_task AS (
                SELECT task_key
                FROM scheduled_tasks
                WHERE enabled = TRUE
                  AND next_run_at <= NOW()
                  AND (locked_at IS NULL OR locked_at < NOW() - INTERVAL '15 minutes')
                ORDER BY next_run_at ASC
                LIMIT 1
                FOR UPDATE SKIP LOCKED
             )
             UPDATE scheduled_tasks st
             SET locked_at = NOW(), locked_by = $1, updated_at = NOW()
             FROM next_task
             WHERE st.task_key = next_task.task_key
             RETURNING st.task_key, st.display_name, st.description, st.enabled,
                       st.interval_seconds, st.last_run_at, st.last_duration_ms,
                       st.last_status, st.last_error, st.next_run_at,
                       st.locked_at, st.locked_by",
        )
        .bind(worker_id)
        .fetch_optional(pool)
        .await?;
        Ok(rec)
    }

    pub async fn complete_scheduled_task(
        pool: &PgPool,
        task_key: &str,
        duration_ms: i64,
        result: Result<(), &str>,
    ) -> Result<(), DbError> {
        let (status, err_msg) = match result {
            Ok(()) => ("ok", ""),
            Err(e) => ("error", e),
        };
        let truncated_err: String = err_msg.chars().take(500).collect();
        sqlx::query(
            "UPDATE scheduled_tasks
             SET last_run_at = NOW(),
                 last_duration_ms = $2,
                 last_status = $3,
                 last_error = $4,
                 next_run_at = NOW() + make_interval(secs => interval_seconds::double precision),
                 locked_at = NULL,
                 locked_by = NULL,
                 updated_at = NOW()
             WHERE task_key = $1",
        )
        .bind(task_key)
        .bind(duration_ms.max(0))
        .bind(status)
        .bind(truncated_err)
        .execute(pool)
        .await?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // DB Health, Control Tower Stats & Retention Hygiene (BP-048 / BP-049 / BP-050)
    // -----------------------------------------------------------------------

    pub async fn load_db_health(pool: &PgPool) -> Result<DbHealthSnapshot, DbError> {
        let pg_version: String = sqlx::query_scalar("SHOW server_version")
            .fetch_one(pool)
            .await?;
        let total_bytes: i64 =
            sqlx::query_scalar("SELECT pg_database_size(current_database())::bigint")
                .fetch_one(pool)
                .await?;
        let tables = sqlx::query_as::<_, TableHealthRow>(
            "SELECT relname::text AS table_name,
                    pg_total_relation_size(relid)::bigint AS total_bytes,
                    pg_indexes_size(relid)::bigint AS index_bytes,
                    COALESCE(n_live_tup, 0)::bigint AS live_tuples,
                    COALESCE(n_dead_tup, 0)::bigint AS dead_tuples,
                    last_autovacuum,
                    last_autoanalyze
             FROM pg_stat_user_tables
             ORDER BY pg_total_relation_size(relid) DESC
             LIMIT 12",
        )
        .fetch_all(pool)
        .await?;

        Ok(DbHealthSnapshot {
            pg_version,
            total_bytes,
            pool_size: pool.size(),
            pool_idle: pool.num_idle(),
            tables,
        })
    }

    /// Runs strictly non-blocking `ANALYZE` on high-churn tables (NEVER `VACUUM FULL`).
    pub async fn run_safe_analyze(pool: &PgPool) -> Result<usize, DbError> {
        const ANALYZE_STMTS: &[&str] = &[
            "ANALYZE posts",
            "ANALYZE topics",
            "ANALYZE boards",
            "ANALYZE users",
            "ANALYZE sessions",
            "ANALYZE jobs",
            "ANALYZE notifications",
            "ANALYZE topic_read_state",
            "ANALYZE online_presence",
            "ANALYZE audit_log",
        ];
        for &stmt in ANALYZE_STMTS {
            sqlx::query(stmt).execute(pool).await?;
        }
        Ok(ANALYZE_STMTS.len())
    }

    pub async fn load_action_needed(pool: &PgPool) -> Result<ActionNeededCounts, DbError> {
        let rec = sqlx::query_as::<_, ActionNeededCounts>(
            "SELECT
                (SELECT COUNT(*) FROM users WHERE status = 'pending_approval') AS pending_users,
                (SELECT COUNT(*) FROM reports WHERE status = 'open') AS open_reports,
                ((SELECT COUNT(*) FROM topics WHERE is_approved = FALSE AND deleted_at IS NULL)
                 + (SELECT COUNT(*) FROM posts WHERE is_approved = FALSE AND deleted_at IS NULL)) AS unapproved_items,
                (SELECT COUNT(*) FROM jobs WHERE status = 'dead') AS dead_jobs,
                (SELECT COUNT(*) FROM installed_plugins WHERE status = 'quarantined') AS quarantined_plugins",
        )
        .fetch_one(pool)
        .await?;
        Ok(rec)
    }

    pub async fn list_recent_audit_entries(
        pool: &PgPool,
        limit: i64,
    ) -> Result<Vec<AuditSnippetRow>, DbError> {
        let rows = sqlx::query_as::<_, AuditSnippetRow>(
            "SELECT id, actor_name_snapshot, action, target_type, target_id, created_at
             FROM audit_log
             ORDER BY created_at DESC, id DESC
             LIMIT $1",
        )
        .bind(limit.clamp(1, 50))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn load_storage_breakdown(pool: &PgPool) -> Result<StorageBreakdown, DbError> {
        let mut out = StorageBreakdown::default();
        if let Ok((cnt, bytes)) = sqlx::query_as::<_, (i64, i64)>(
            "SELECT COUNT(*)::bigint, COALESCE(SUM(byte_size), 0)::bigint FROM attachments",
        )
        .fetch_one(pool)
        .await
        {
            out.attachments_count = cnt;
            out.attachments_bytes = bytes;
        }
        if let Ok(cnt) = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*)::bigint FROM users WHERE avatar_storage_key IS NOT NULL AND avatar_storage_key <> ''",
        )
        .fetch_one(pool)
        .await
        {
            out.avatars_count = cnt;
        }
        if let Ok((cnt, bytes)) = sqlx::query_as::<_, (i64, i64)>(
            "SELECT COUNT(*)::bigint, COALESCE(SUM(byte_size), 0)::bigint FROM external_image_cache WHERE status = 'ok'",
        )
        .fetch_one(pool)
        .await
        {
            out.mirrored_images_count = cnt;
            out.mirrored_images_bytes = bytes;
        }
        // Optional embed thumbnail cache stats (present after migration 0019 / plugin migration)
        if let Ok((cnt, bytes)) = sqlx::query_as::<_, (i64, i64)>(
            "SELECT COUNT(*)::bigint, COALESCE(SUM(thumbnail_byte_size), 0)::bigint
             FROM plg_embeds_cache
             WHERE thumbnail_key IS NOT NULL AND thumbnail_key <> ''",
        )
        .fetch_one(pool)
        .await
        {
            out.embed_thumbnails_count = cnt;
            out.embed_thumbnails_bytes = bytes;
        }
        if let Ok((cnt, bytes)) = sqlx::query_as::<_, (i64, i64)>(
            "SELECT COUNT(*)::bigint, COALESCE(SUM(byte_size), 0)::bigint
             FROM user_data_exports WHERE status = 'ready'",
        )
        .fetch_one(pool)
        .await
        {
            out.exports_count = cnt;
            out.exports_bytes = bytes;
        }
        if let Ok(cnt) = sqlx::query_scalar::<_, i64>("SELECT COUNT(*)::bigint FROM smileys")
            .fetch_one(pool)
            .await
        {
            out.smileys_count = cnt;
        }
        if let Ok(cnt) = sqlx::query_scalar::<_, i64>("SELECT COUNT(*)::bigint FROM custom_gifs")
            .fetch_one(pool)
            .await
        {
            out.gifs_count = cnt;
        }
        Ok(out)
    }

    pub async fn retry_dead_jobs(pool: &PgPool) -> Result<u64, DbError> {
        let r = sqlx::query(
            "UPDATE jobs
             SET status = 'pending',
                 attempts = 0,
                 run_at = NOW(),
                 locked_at = NULL,
                 locked_by = NULL,
                 last_error = NULL
             WHERE status = 'dead'",
        )
        .execute(pool)
        .await?;
        Ok(r.rows_affected())
    }

    pub async fn prune_jobs_history(
        pool: &PgPool,
        completed_days: i32,
        dead_days: i32,
    ) -> Result<(u64, u64), DbError> {
        let c = sqlx::query(
            "DELETE FROM jobs
             WHERE status = 'completed'
               AND created_at < NOW() - make_interval(days => $1)",
        )
        .bind(completed_days.max(1))
        .execute(pool)
        .await?
        .rows_affected();
        let d = sqlx::query(
            "DELETE FROM jobs
             WHERE status = 'dead'
               AND created_at < NOW() - make_interval(days => $1)",
        )
        .bind(dead_days.max(1))
        .execute(pool)
        .await?
        .rows_affected();
        Ok((c, d))
    }

    pub async fn prune_expired_exports(pool: &PgPool) -> Result<Vec<String>, DbError> {
        let keys: Vec<Option<String>> = sqlx::query_scalar(
            "DELETE FROM user_data_exports
             WHERE expires_at < NOW()
             RETURNING storage_key",
        )
        .fetch_all(pool)
        .await?;
        Ok(keys
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect())
    }

    pub async fn prune_old_read_notifications(pool: &PgPool, days: i32) -> Result<u64, DbError> {
        let r = sqlx::query(
            "DELETE FROM notifications
             WHERE read_at IS NOT NULL
               AND read_at < NOW() - make_interval(days => $1)",
        )
        .bind(days.max(1))
        .execute(pool)
        .await?;
        Ok(r.rows_affected())
    }

    pub async fn purge_old_recycle_bin_topics(pool: &PgPool, days: i32) -> Result<u64, DbError> {
        let r = sqlx::query(
            "DELETE FROM topics
             WHERE deleted_at IS NOT NULL
               AND deleted_at < NOW() - make_interval(days => $1)",
        )
        .bind(days.max(1))
        .execute(pool)
        .await?;
        Ok(r.rows_affected())
    }
}

fn normalize_optional_redirect_url(raw: Option<&str>) -> Result<Option<String>, DbError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if s.starts_with("https://") || s.starts_with("http://") || s.starts_with('/') {
        Ok(Some(s.to_string()))
    } else {
        Err(DbError::InvalidInput(
            "Redirect URL must start with https://, http://, or /.".to_string(),
        ))
    }
}

/// Checks if an email's domain matches any entry (exact or subdomain) in a newline/comma-separated blocklist.
#[must_use]
pub fn is_email_domain_blocked(email: &str, blocklist: &str) -> bool {
    let Some((_, domain_raw)) = email.trim().rsplit_once('@') else {
        return false;
    };
    let domain = domain_raw.trim().to_ascii_lowercase();
    if domain.is_empty() {
        return false;
    }
    for entry in blocklist.split([',', '\n', ';', ' ']) {
        let blocked = entry
            .trim()
            .trim_start_matches('@')
            .trim_start_matches('.')
            .to_ascii_lowercase();
        if blocked.is_empty() {
            continue;
        }
        if domain == blocked || domain.ends_with(&format!(".{blocked}")) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_domain_blocklist_matches_exact_and_subdomains() {
        let list = "mailinator.com, tempmail.org\n@disposable.net";
        assert!(is_email_domain_blocked("user@mailinator.com", list));
        assert!(is_email_domain_blocked("user@sub.mailinator.com", list));
        assert!(is_email_domain_blocked("a@DISPOSABLE.NET", list));
        assert!(!is_email_domain_blocked("user@notmailinator.com", list));
        assert!(!is_email_domain_blocked("user@example.org", list));
    }
}
