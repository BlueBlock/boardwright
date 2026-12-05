//! Deterministic RBAC permission evaluator following Spec #2 precedence rules.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};

use crate::types::{AccountStatus, BoardId, GUEST_GROUP_ID, GroupId, REGISTERED_GROUP_ID, UserId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionEffect {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionScope {
    Global,
    Board,
}

#[derive(Debug, Clone)]
pub struct ViewerIdentity {
    pub id: UserId,
    pub status: AccountStatus,
    pub is_admin: bool,
    pub is_staff: bool,
    pub has_full_ban: bool,
    pub has_post_only_ban: bool,
    pub primary_group_id: GroupId,
    pub effective_group_ids: Vec<GroupId>,
    pub moderated_boards: HashSet<BoardId>,
}

#[derive(Debug, Default, Clone)]
pub struct PermissionSnapshot {
    pub allow_guest_access: bool,
    /// `(group_id, permission_key) -> effect`
    pub global_rules: HashMap<(GroupId, String), PermissionEffect>,
    /// `board_id -> profile_id`
    pub board_profiles: HashMap<BoardId, i64>,
    /// `(profile_id, group_id, permission_key) -> effect`
    pub board_rules: HashMap<(i64, GroupId, String), PermissionEffect>,
}

pub const BOARD_MODERATOR_BUNDLE: &[&str] = &[
    "board.view",
    "topic.create",
    "topic.create_poll",
    "post.reply",
    "post.edit_own",
    "post.delete_own",
    "post.view_revisions",
    "post.bypass_approval",
    "topic.lock_own",
    "attachment.view_inline",
    "attachment.download",
    "attachment.upload",
    "poll.vote",
    "post.report",
    "mod.approve_posts",
    "mod.edit_any",
    "mod.delete_any",
    "mod.lock_any",
    "mod.sticky",
    "mod.move",
    "mod.split_merge",
    "mod.reply_ban",
    "mod.reply_locked",
    "mod.view_ips",
];

pub const WRITE_PERMISSIONS: &[&str] = &[
    "topic.create",
    "topic.create_poll",
    "post.reply",
    "post.edit_own",
    "post.delete_own",
    "topic.lock_own",
    "attachment.upload",
    "poll.vote",
    "post.report",
    "pm.use",
    "pm.add_participants",
];

pub struct PermissionEvaluator<'a> {
    snapshot: &'a PermissionSnapshot,
}

impl<'a> PermissionEvaluator<'a> {
    pub fn new(snapshot: &'a PermissionSnapshot) -> Self {
        Self { snapshot }
    }

    pub fn can_global(&self, viewer: Option<&ViewerIdentity>, perm_key: &str) -> bool {
        self.evaluate(viewer, perm_key, None)
    }

    pub fn can_board(
        &self,
        viewer: Option<&ViewerIdentity>,
        perm_key: &str,
        board_id: BoardId,
    ) -> bool {
        self.evaluate(viewer, perm_key, Some(board_id))
    }

    pub fn can_moderate_board(&self, viewer: &ViewerIdentity, board_id: BoardId) -> bool {
        self.can_board(Some(viewer), "mod.lock_any", board_id)
            || self.can_board(Some(viewer), "mod.delete_any", board_id)
            || self.can_board(Some(viewer), "mod.approve_posts", board_id)
    }

    pub fn allowed_boards(&self, viewer: Option<&ViewerIdentity>) -> Vec<BoardId> {
        self.snapshot
            .board_profiles
            .keys()
            .copied()
            .filter(|&b| self.can_board(viewer, "board.view", b))
            .collect()
    }

    pub fn can_reply_to_topic(
        &self,
        viewer: Option<&ViewerIdentity>,
        board_id: BoardId,
        topic_is_locked: bool,
        topic_reply_ban_expires: Option<Option<DateTime<Utc>>>,
        now: DateTime<Utc>,
    ) -> bool {
        if !self.can_board(viewer, "post.reply", board_id) {
            return false;
        }
        let Some(user) = viewer else {
            return false;
        };
        if !user.is_admin
            && let Some(maybe_exp) = topic_reply_ban_expires
            && maybe_exp.is_none_or(|exp| exp > now)
        {
            return false;
        }
        !(topic_is_locked && !self.can_board(viewer, "mod.reply_locked", board_id))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn can_edit_post(
        &self,
        viewer: Option<&ViewerIdentity>,
        board_id: BoardId,
        post_author_id: Option<UserId>,
        topic_is_locked: bool,
        post_created_at: DateTime<Utc>,
        own_edit_limit_seconds: Option<i64>,
        now: DateTime<Utc>,
    ) -> bool {
        if self.can_board(viewer, "mod.edit_any", board_id) {
            return true;
        }
        let Some(user) = viewer else {
            return false;
        };
        if post_author_id != Some(user.id) {
            return false;
        }
        if topic_is_locked && !self.can_board(viewer, "mod.reply_locked", board_id) {
            return false;
        }
        if !self.can_board(viewer, "post.edit_own", board_id) {
            return false;
        }
        if let Some(limit) = own_edit_limit_seconds
            && limit > 0
            && (now - post_created_at).num_seconds() > limit
        {
            return false;
        }
        true
    }

    fn evaluate(
        &self,
        viewer: Option<&ViewerIdentity>,
        perm_key: &str,
        board_id: Option<BoardId>,
    ) -> bool {
        // 1. Private-forum isolation gate
        if !self.snapshot.allow_guest_access && viewer.is_none() {
            return false;
        }

        // 2. Guest evaluation
        let Some(user) = viewer else {
            return self.lookup_rule_for_group(GUEST_GROUP_ID, perm_key, board_id)
                == Some(PermissionEffect::Allow);
        };

        // 3. Account status and full ban gate
        if user.status != AccountStatus::Active || user.has_full_ban {
            return false;
        }

        // 4. Administrator bypass
        if user.is_admin {
            return true;
        }

        // 5. Post-only ban blocks all write permissions
        if user.has_post_only_ban && WRITE_PERMISSIONS.contains(&perm_key) {
            return false;
        }

        // 6. Effective group set
        let mut groups = Vec::with_capacity(user.effective_group_ids.len() + 2);
        groups.push(REGISTERED_GROUP_ID);
        groups.push(user.primary_group_id);
        for &g in &user.effective_group_ids {
            if !groups.contains(&g) {
                groups.push(g);
            }
        }

        // 7. Deny-wins across all non-admin groups
        let mut any_allow = false;
        for group_id in groups {
            match self.lookup_rule_for_group(group_id, perm_key, board_id) {
                Some(PermissionEffect::Deny) => return false,
                Some(PermissionEffect::Allow) => any_allow = true,
                None => {}
            }
        }

        // 8. Explicit Allow
        if any_allow {
            return true;
        }

        // 9. Board moderator bundle (can still be overridden by explicit Deny in step 7)
        if let Some(bid) = board_id
            && user.moderated_boards.contains(&bid)
            && BOARD_MODERATOR_BUNDLE.contains(&perm_key)
        {
            return true;
        }

        // 10. Default deny
        false
    }

    fn lookup_rule_for_group(
        &self,
        group_id: GroupId,
        perm_key: &str,
        board_id: Option<BoardId>,
    ) -> Option<PermissionEffect> {
        match board_id {
            Some(bid) => {
                let profile_id = *self.snapshot.board_profiles.get(&bid)?;
                self.snapshot
                    .board_rules
                    .get(&(profile_id, group_id, perm_key.to_string()))
                    .copied()
            }
            None => self
                .snapshot
                .global_rules
                .get(&(group_id, perm_key.to_string()))
                .copied(),
        }
    }
}
