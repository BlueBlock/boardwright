//! PostgreSQL loaders for `bw_core::rbac::PermissionSnapshot` and `ViewerIdentity`.

use std::collections::{HashMap, HashSet};

use bw_core::rbac::{PermissionEffect, PermissionSnapshot, ViewerIdentity};
use bw_core::types::{AccountStatus, BoardId, GroupId, UserId};
use sqlx::PgPool;

use crate::error::DbError;

pub struct RbacRepo;

impl RbacRepo {
    /// Loads all global/board permission rules and guest-access flag into an immutable snapshot.
    pub async fn load_permission_snapshot(pool: &PgPool) -> Result<PermissionSnapshot, DbError> {
        let allow_guest_fut = sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT value FROM settings WHERE key = 'site.allow_guest_access'",
        )
        .fetch_optional(pool);
        let global_rows_fut = sqlx::query_as::<_, (i64, String, String)>(
            "SELECT group_id, permission_key, effect FROM global_permissions",
        )
        .fetch_all(pool);
        let board_rows_fut =
            sqlx::query_as::<_, (i64, i64)>("SELECT id, permission_profile_id FROM boards")
                .fetch_all(pool);
        let board_rule_rows_fut = sqlx::query_as::<_, (i64, i64, String, String)>(
            "SELECT profile_id, group_id, permission_key, effect FROM board_permissions",
        )
        .fetch_all(pool);

        let (allow_guest, global_rows, board_rows, board_rule_rows) = tokio::try_join!(
            allow_guest_fut,
            global_rows_fut,
            board_rows_fut,
            board_rule_rows_fut,
        )?;

        let allow_guest_access = allow_guest
            .as_ref()
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);

        let mut global_rules = HashMap::with_capacity(global_rows.len());
        for (gid, key, effect) in global_rows {
            if let Some(parsed) = parse_effect(&effect) {
                global_rules.insert((GroupId(gid), key), parsed);
            }
        }

        let mut board_profiles = HashMap::with_capacity(board_rows.len());
        for (bid, pid) in board_rows {
            board_profiles.insert(BoardId(bid), pid);
        }

        let mut board_rules = HashMap::with_capacity(board_rule_rows.len());
        for (pid, gid, key, effect) in board_rule_rows {
            if let Some(parsed) = parse_effect(&effect) {
                board_rules.insert((pid, GroupId(gid), key), parsed);
            }
        }

        Ok(PermissionSnapshot {
            allow_guest_access,
            global_rules,
            board_profiles,
            board_rules,
        })
    }

    /// Loads a user's effective groups, staff/admin flags, active bans, and moderated boards.
    pub async fn load_viewer_identity(
        pool: &PgPool,
        user_id: UserId,
    ) -> Result<Option<ViewerIdentity>, DbError> {
        let user_row: Option<(String, i64)> =
            sqlx::query_as("SELECT status, primary_group_id FROM users WHERE id = $1")
                .bind(user_id.0)
                .fetch_optional(pool)
                .await?;

        let Some((status_str, primary_group_id)) = user_row else {
            return Ok(None);
        };

        let status = match status_str.as_str() {
            "pending_email" => AccountStatus::PendingEmail,
            "pending_approval" => AccountStatus::PendingApproval,
            "active" => AccountStatus::Active,
            _ => AccountStatus::Deactivated,
        };

        // Effective group IDs include primary group and explicit secondary groups.
        let group_rows: Vec<(i64, bool, bool)> = sqlx::query_as(
            "SELECT g.id, g.is_staff, g.is_admin
             FROM groups g
             WHERE g.id = $2
                OR EXISTS (
                    SELECT 1 FROM user_groups ug
                    WHERE ug.user_id = $1 AND ug.group_id = g.id
                )",
        )
        .bind(user_id.0)
        .bind(primary_group_id)
        .fetch_all(pool)
        .await?;

        let mut effective_group_ids = Vec::with_capacity(group_rows.len());
        let mut is_staff = false;
        let mut is_admin = false;
        for (gid, g_staff, g_admin) in group_rows {
            effective_group_ids.push(GroupId(gid));
            is_staff |= g_staff;
            is_admin |= g_admin;
        }

        // Active account-scoped bans (`full` or `post_only`).
        let ban_scopes: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT b.scope
             FROM bans b
             JOIN ban_rules br ON br.ban_id = b.id
             WHERE br.rule_type = 'user_id'
               AND br.target_user_id = $1
               AND (b.expires_at IS NULL OR b.expires_at > NOW())",
        )
        .bind(user_id.0)
        .fetch_all(pool)
        .await?;

        let has_full_ban = ban_scopes.iter().any(|s| s == "full");
        let has_post_only_ban = ban_scopes.iter().any(|s| s == "post_only");

        let mod_boards: Vec<i64> = sqlx::query_scalar(
            "SELECT DISTINCT board_id FROM (
                 SELECT bm.board_id
                 FROM board_moderators bm
                 WHERE bm.user_id = $1
                 UNION
                 SELECT bmg.board_id
                 FROM board_moderator_groups bmg
                 WHERE bmg.group_id = ANY($2)
             ) sub",
        )
        .bind(user_id.0)
        .bind(effective_group_ids.iter().map(|g| g.0).collect::<Vec<_>>())
        .fetch_all(pool)
        .await?;

        let moderated_boards: HashSet<BoardId> = mod_boards.into_iter().map(BoardId).collect();

        Ok(Some(ViewerIdentity {
            id: user_id,
            status,
            is_admin,
            is_staff,
            has_full_ban,
            has_post_only_ban,
            primary_group_id: GroupId(primary_group_id),
            effective_group_ids,
            moderated_boards,
        }))
    }
}

fn parse_effect(raw: &str) -> Option<PermissionEffect> {
    match raw {
        "allow" => Some(PermissionEffect::Allow),
        "deny" => Some(PermissionEffect::Deny),
        _ => None,
    }
}
