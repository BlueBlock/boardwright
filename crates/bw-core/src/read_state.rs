//! Cutoff-safe 3-tier monotonic read-state math (Spec #5).

use std::collections::{HashMap, HashSet};

use crate::types::{BoardId, PmMessageId, PostId};

/// Computes the 3-tier monotonic read watermark for `(user, board, topic)`.
#[must_use]
pub fn effective_read_post_id(
    user_read_cutoff: PostId,
    board_cutoff: Option<PostId>,
    topic_last_read: Option<PostId>,
) -> PostId {
    let u = user_read_cutoff.0.max(0);
    let b = board_cutoff.map_or(0, |id| id.0.max(0));
    let t = topic_last_read.map_or(0, |id| id.0.max(0));
    PostId(u.max(b).max(t))
}

/// Returns `true` when a visible topic has unseen posts for the viewer.
#[must_use]
pub fn is_topic_unread(
    topic_last_post_id: Option<PostId>,
    effective_read: PostId,
    is_unwatched: bool,
) -> bool {
    if is_unwatched {
        return false;
    }
    topic_last_post_id.is_some_and(|last| last.0 > effective_read.0)
}

/// Rejects negative cutoffs and clamps client-submitted cutoffs against `current_max_post_id`
/// so a tampered POST payload cannot permanently blind unread tracking.
#[must_use]
pub fn clamp_cutoff_post_id(submitted: PostId, current_max_post_id: PostId) -> Option<PostId> {
    if submitted.0 < 0 {
        return None;
    }
    Some(PostId(submitted.0.min(current_max_post_id.0.max(0))))
}

/// Returns `true` when viewing a topic page actually advances the user's topic read pointer.
#[must_use]
pub fn should_advance_topic_read(page_max_post_id: Option<PostId>, effective_read: PostId) -> bool {
    page_max_post_id.is_some_and(|pmax| pmax.0 > effective_read.0)
}

/// Rolls up unread status bottom-up across the *accessible* board hierarchy.
/// A board is unread if it directly has unread topics OR any accessible descendant sub-board does.
#[must_use]
pub fn rollup_board_unread(
    board_parents: &[(BoardId, Option<BoardId>)],
    direct_unread_boards: &HashSet<BoardId>,
) -> HashSet<BoardId> {
    let accessible: HashSet<BoardId> = board_parents.iter().map(|(id, _)| *id).collect();
    let parent_map: HashMap<BoardId, Option<BoardId>> = board_parents.iter().copied().collect();
    let mut unread = HashSet::new();

    for &b_id in direct_unread_boards {
        if !accessible.contains(&b_id) {
            continue;
        }
        let mut cur = Some(b_id);
        let mut hops = 0;
        while let Some(id) = cur {
            if hops > board_parents.len() {
                break; // Guard against malformed cycle in input
            }
            if !accessible.contains(&id) {
                break;
            }
            unread.insert(id);
            cur = parent_map.get(&id).copied().flatten();
            hops += 1;
        }
    }

    unread
}

/// Evaluates whether a PM conversation is unread for a participant, respecting `joined_at_pm_id`.
#[must_use]
pub fn is_pm_unread(
    last_message_id: Option<PmMessageId>,
    joined_at_pm_id: PmMessageId,
    last_read_pm_id: PmMessageId,
    is_deleted: bool,
) -> bool {
    if is_deleted {
        return false;
    }
    let Some(last) = last_message_id else {
        return false;
    };
    let fence = joined_at_pm_id.0.max(last_read_pm_id.0).max(0);
    last.0 > fence
}
