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

/// Input descriptor for rolling up topic/post counts and latest post across accessible boards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoardRollupInput {
    pub id: BoardId,
    pub parent_id: Option<BoardId>,
    pub is_redirect: bool,
    pub topic_count: i32,
    pub post_count: i32,
    pub last_post_id: Option<i64>,
    pub last_post_ts_secs: Option<i64>,
}

/// Rolled-up display totals and winning latest-post source board for a visible board.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BoardRollupOutput {
    pub topic_count: i32,
    pub post_count: i32,
    pub latest_source_board_id: Option<BoardId>,
    pub latest_post_id: Option<i64>,
    pub latest_post_ts_secs: Option<i64>,
}

/// Rolls up `topic_count`, `post_count`, and newest `last_post` bottom-up across the
/// *accessible* board hierarchy. Redirect boards are excluded from rollup and never
/// accumulate descendant stats; restricted boards absent from `boards` never leak upward.
#[must_use]
pub fn rollup_board_activity(boards: &[BoardRollupInput]) -> HashMap<BoardId, BoardRollupOutput> {
    let accessible: HashSet<BoardId> = boards.iter().map(|b| b.id).collect();
    let by_id: HashMap<BoardId, &BoardRollupInput> = boards.iter().map(|b| (b.id, b)).collect();
    let mut out: HashMap<BoardId, BoardRollupOutput> = HashMap::with_capacity(boards.len());

    for b in boards {
        if b.is_redirect {
            out.insert(b.id, BoardRollupOutput::default());
            continue;
        }
        let own_topics = b.topic_count.max(0);
        let own_posts = b.post_count.max(0);
        let own_key = match (b.last_post_ts_secs, b.last_post_id) {
            (Some(ts), Some(pid)) => Some((ts, pid)),
            _ => None,
        };

        let mut cur = Some(b.id);
        let mut hops = 0usize;
        while let Some(id) = cur {
            if hops > boards.len() || !accessible.contains(&id) {
                break;
            }
            let Some(node) = by_id.get(&id) else {
                break;
            };
            if !node.is_redirect {
                let entry = out.entry(id).or_default();
                entry.topic_count = entry.topic_count.saturating_add(own_topics);
                entry.post_count = entry.post_count.saturating_add(own_posts);
                if let Some((ts, pid)) = own_key {
                    let cur_key = match (entry.latest_post_ts_secs, entry.latest_post_id) {
                        (Some(ets), Some(epid)) => Some((ets, epid)),
                        _ => None,
                    };
                    if cur_key.is_none_or(|ck| (ts, pid) > ck) {
                        entry.latest_source_board_id = Some(b.id);
                        entry.latest_post_id = Some(pid);
                        entry.latest_post_ts_secs = Some(ts);
                    }
                }
            }
            cur = node.parent_id;
            hops += 1;
        }
    }

    out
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
