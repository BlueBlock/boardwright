//! Live online presence tracking, honest spider vs. guest classification,
//! simultaneous peaks, and RBAC-safe Who's Online queries.

use std::collections::HashSet;

use bw_core::types::{BoardId, TopicId, UserId};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;
use crate::settings::GuestDisplayMode;

/// Default sliding window (in minutes) for counting a user or visitor as online.
pub const ONLINE_WINDOW_MINUTES: i32 = 15;

/// Well-known search-engine and web-crawler User-Agent substrings mapped to display names.
/// Unmatched unauthenticated requests are honestly classified as unidentified Guests.
const KNOWN_SPIDERS: &[(&str, &str)] = &[
    ("googlebot", "Googlebot"),
    ("google-inspectiontool", "Google Inspection"),
    ("adsbot-google", "Google AdsBot"),
    ("bingbot", "Bingbot"),
    ("msnbot", "MSNBot"),
    ("duckduckbot", "DuckDuckBot"),
    ("yandexbot", "YandexBot"),
    ("baiduspider", "Baiduspider"),
    ("applebot", "Applebot"),
    ("slurp", "Yahoo! Slurp"),
    ("sogou", "Sogou Spider"),
    ("exabot", "Exabot"),
    ("petalbot", "PetalBot"),
    ("ahrefsbot", "AhrefsBot"),
    ("semrushbot", "SemrushBot"),
    ("mj12bot", "Majestic Bot"),
    ("dotbot", "DotBot"),
    ("ia_archiver", "Internet Archive"),
    ("archive.org_bot", "Internet Archive"),
    ("facebot", "Facebook Crawler"),
    ("facebookexternalhit", "Facebook Crawler"),
    ("twitterbot", "Twitterbot"),
    ("discordbot", "Discordbot"),
    ("linkedinbot", "LinkedInBot"),
    ("feedfetcher", "Feedfetcher"),
];

/// Classifies a User-Agent string as a known search-engine/crawler spider, if matched.
/// Returns `None` for normal browsers and unidentified automated clients.
#[must_use]
pub fn detect_spider_name(user_agent: &str) -> Option<&'static str> {
    if user_agent.is_empty() {
        return None;
    }
    let lower = user_agent.to_ascii_lowercase();
    for &(needle, label) in KNOWN_SPIDERS {
        if lower.contains(needle) {
            return Some(label);
        }
    }
    None
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct OnlineMemberEntry {
    pub user_id: i64,
    pub username: String,
    pub display_name: String,
    pub group_name: Option<String>,
    pub group_color: Option<String>,
    pub is_hidden: bool,
    pub last_seen_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OnlineSnapshot {
    pub members: Vec<OnlineMemberEntry>,
    pub visible_members_count: i64,
    pub hidden_members_count: i64,
    pub total_members_online: i64,
    pub spiders_online: i64,
    pub guests_online: i64,
    pub peak_today_members: i32,
    pub peak_today_at: Option<DateTime<Utc>>,
    pub peak_ever_members: i32,
    pub peak_ever_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScopeViewersSnapshot {
    pub members: Vec<OnlineMemberEntry>,
    pub visible_members_count: i64,
    pub hidden_members_count: i64,
    pub spiders_online: i64,
    pub guests_online: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct WhoOnlineRow {
    pub kind: String, // "member" | "spider" | "guest"
    pub user_id: Option<i64>,
    pub username: Option<String>,
    pub display_name: String,
    pub group_name: Option<String>,
    pub group_color: Option<String>,
    pub is_hidden: bool,
    pub location_label: String,
    pub location_url: Option<String>,
    pub last_seen_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
struct PeakRow {
    scope: String,
    members_peak: i32,
    members_peak_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
struct WhoDbRow {
    user_id: Option<i64>,
    username: Option<String>,
    display_name: Option<String>,
    group_name: Option<String>,
    group_color: Option<String>,
    is_hidden: bool,
    spider_name: Option<String>,
    current_action: String,
    current_board_id: Option<i64>,
    board_name: Option<String>,
    board_slug: Option<String>,
    current_topic_id: Option<i64>,
    topic_title: Option<String>,
    topic_slug: Option<String>,
    topic_board_id: Option<i64>,
    topic_visible: bool,
    last_seen_at: DateTime<Utc>,
}

pub struct PresenceRepo;

impl PresenceRepo {
    /// Upserts live presence for an authenticated user and refreshes `users.last_active_at`.
    pub async fn record_member_presence(
        pool: &PgPool,
        user_id: UserId,
        is_hidden: bool,
        action: &str,
        board_id: Option<BoardId>,
        topic_id: Option<TopicId>,
    ) -> Result<(), DbError> {
        let key = format!("u:{}", user_id.0);
        let action_clean = truncate_action(action);
        sqlx::query(
            "INSERT INTO online_presence (
                visitor_key, user_id, is_hidden, spider_name,
                current_action, current_board_id, current_topic_id, last_seen_at
             )
             VALUES (
                $1,
                $2,
                $3,
                NULL,
                $4,
                (SELECT id FROM boards WHERE id = $5),
                (SELECT id FROM topics WHERE id = $6),
                NOW()
             )
             ON CONFLICT (visitor_key) DO UPDATE SET
                user_id = EXCLUDED.user_id,
                is_hidden = EXCLUDED.is_hidden,
                spider_name = NULL,
                current_action = EXCLUDED.current_action,
                current_board_id = EXCLUDED.current_board_id,
                current_topic_id = EXCLUDED.current_topic_id,
                last_seen_at = NOW()",
        )
        .bind(&key)
        .bind(user_id.0)
        .bind(is_hidden)
        .bind(action_clean)
        .bind(board_id.map(|b| b.0))
        .bind(topic_id.map(|t| t.0))
        .execute(pool)
        .await?;

        sqlx::query("UPDATE users SET last_active_at = NOW() WHERE id = $1")
            .bind(user_id.0)
            .execute(pool)
            .await?;

        Ok(())
    }

    /// Upserts live presence for an unauthenticated visitor (spider or guest).
    pub async fn record_guest_presence(
        pool: &PgPool,
        visitor_key: &str,
        spider_name: Option<&str>,
        action: &str,
        board_id: Option<BoardId>,
        topic_id: Option<TopicId>,
    ) -> Result<(), DbError> {
        let action_clean = truncate_action(action);
        sqlx::query(
            "INSERT INTO online_presence (
                visitor_key, user_id, is_hidden, spider_name,
                current_action, current_board_id, current_topic_id, last_seen_at
             )
             VALUES (
                $1,
                NULL,
                FALSE,
                $2,
                $3,
                (SELECT id FROM boards WHERE id = $4),
                (SELECT id FROM topics WHERE id = $5),
                NOW()
             )
             ON CONFLICT (visitor_key) DO UPDATE SET
                spider_name = EXCLUDED.spider_name,
                current_action = EXCLUDED.current_action,
                current_board_id = EXCLUDED.current_board_id,
                current_topic_id = EXCLUDED.current_topic_id,
                last_seen_at = NOW()",
        )
        .bind(visitor_key)
        .bind(spider_name)
        .bind(action_clean)
        .bind(board_id.map(|b| b.0))
        .bind(topic_id.map(|t| t.0))
        .execute(pool)
        .await?;

        Ok(())
    }

    /// Removes stale presence entries older than `window_minutes`.
    pub async fn prune_stale(pool: &PgPool, window_minutes: i32) -> Result<u64, DbError> {
        let mins = window_minutes.clamp(1, 1440);
        let res = sqlx::query(
            "DELETE FROM online_presence
             WHERE last_seen_at < NOW() - make_interval(mins => $1)",
        )
        .bind(mins)
        .execute(pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// Counts live members (excluding bots), hidden members, spiders, and guests in the window.
    pub async fn count_live_buckets(
        pool: &PgPool,
        window_minutes: i32,
    ) -> Result<(i32, i32, i32, i32), DbError> {
        let mins = window_minutes.clamp(1, 1440);
        let (members_total, hidden_members, spiders, guests): (i64, i64, i64, i64) =
            sqlx::query_as(
                "SELECT
                    COUNT(*) FILTER (WHERE p.user_id IS NOT NULL AND u.status = 'active' AND u.is_bot = FALSE) AS members_total,
                    COUNT(*) FILTER (WHERE p.user_id IS NOT NULL AND u.status = 'active' AND u.is_bot = FALSE AND p.is_hidden = TRUE) AS hidden_members,
                    COUNT(*) FILTER (WHERE p.user_id IS NULL AND p.spider_name IS NOT NULL) AS spiders,
                    COUNT(*) FILTER (WHERE p.user_id IS NULL AND p.spider_name IS NULL) AS guests
                 FROM online_presence p
                 LEFT JOIN users u ON u.id = p.user_id
                 WHERE p.last_seen_at >= NOW() - make_interval(mins => $1)",
            )
            .bind(mins)
            .fetch_one(pool)
            .await?;

        Ok((
            i32::try_from(members_total).unwrap_or(0),
            i32::try_from(hidden_members).unwrap_or(0),
            i32::try_from(spiders).unwrap_or(0),
            i32::try_from(guests).unwrap_or(0),
        ))
    }

    /// Updates simultaneous online peaks (`all_time` and today's UTC date) from live presence counts.
    pub async fn update_peaks_from_counts(
        pool: &PgPool,
        members_online: i32,
        guests_and_spiders: i32,
    ) -> Result<(), DbError> {
        let total = members_online.saturating_add(guests_and_spiders);
        let today_scope = format!("day:{}", Utc::now().format("%Y-%m-%d"));
        for scope in ["all_time", today_scope.as_str()] {
            sqlx::query(
                "INSERT INTO plg_activity_peaks (
                    scope, members_peak, members_peak_at,
                    guests_peak, guests_peak_at,
                    total_peak, total_peak_at
                 )
                 VALUES ($1, $2, NOW(), $3, NOW(), $4, NOW())
                 ON CONFLICT (scope) DO UPDATE SET
                    members_peak_at = CASE WHEN EXCLUDED.members_peak > plg_activity_peaks.members_peak THEN NOW() ELSE plg_activity_peaks.members_peak_at END,
                    members_peak    = GREATEST(plg_activity_peaks.members_peak, EXCLUDED.members_peak),
                    guests_peak_at  = CASE WHEN EXCLUDED.guests_peak > plg_activity_peaks.guests_peak THEN NOW() ELSE plg_activity_peaks.guests_peak_at END,
                    guests_peak     = GREATEST(plg_activity_peaks.guests_peak, EXCLUDED.guests_peak),
                    total_peak_at   = CASE WHEN EXCLUDED.total_peak > plg_activity_peaks.total_peak THEN NOW() ELSE plg_activity_peaks.total_peak_at END,
                    total_peak      = GREATEST(plg_activity_peaks.total_peak, EXCLUDED.total_peak)",
            )
            .bind(scope)
            .bind(members_online.max(0))
            .bind(guests_and_spiders.max(0))
            .bind(total.max(0))
            .execute(pool)
            .await?;
        }
        Ok(())
    }

    /// Loads the Board Index / Info Center online snapshot honoring `hide_online` and `guest_display_mode`.
    pub async fn load_online_snapshot(
        pool: &PgPool,
        viewer_is_staff: bool,
        guest_display_mode: GuestDisplayMode,
        window_minutes: i32,
    ) -> Result<OnlineSnapshot, DbError> {
        let mins = window_minutes.clamp(1, 1440);
        let all_members: Vec<OnlineMemberEntry> = sqlx::query_as(
            "SELECT u.id AS user_id, u.username, u.display_name,
                    g.name AS group_name, g.badge_color AS group_color,
                    p.is_hidden, p.last_seen_at
             FROM online_presence p
             JOIN users u ON u.id = p.user_id
             LEFT JOIN groups g ON g.id = u.primary_group_id
             WHERE p.user_id IS NOT NULL
               AND u.status = 'active'
               AND u.is_bot = FALSE
               AND p.last_seen_at >= NOW() - make_interval(mins => $1)
             ORDER BY p.last_seen_at DESC, u.display_name ASC
             LIMIT 200",
        )
        .bind(mins)
        .fetch_all(pool)
        .await?;

        let (members_total_i32, hidden_i32, spiders_i32, guests_i32) =
            Self::count_live_buckets(pool, mins).await?;

        // Keep peaks fresh on load if current live count surpasses recorded peak.
        if members_total_i32 > 0 || spiders_i32 > 0 || guests_i32 > 0 {
            let _ =
                Self::update_peaks_from_counts(pool, members_total_i32, spiders_i32 + guests_i32)
                    .await;
        }

        let today_scope = format!("day:{}", Utc::now().format("%Y-%m-%d"));
        let peak_rows: Vec<PeakRow> = sqlx::query_as(
            "SELECT scope, members_peak, members_peak_at
             FROM plg_activity_peaks
             WHERE scope = 'all_time' OR scope = $1",
        )
        .bind(&today_scope)
        .fetch_all(pool)
        .await?;

        let mut peak_today_members = members_total_i32;
        let mut peak_today_at = None;
        let mut peak_ever_members = members_total_i32;
        let mut peak_ever_at = None;

        for pr in peak_rows {
            if pr.scope == "all_time" {
                peak_ever_members = pr.members_peak.max(members_total_i32);
                peak_ever_at = Some(pr.members_peak_at);
            } else if pr.scope == today_scope {
                peak_today_members = pr.members_peak.max(members_total_i32);
                peak_today_at = Some(pr.members_peak_at);
            }
        }

        let visible_members: Vec<OnlineMemberEntry> = if viewer_is_staff {
            all_members
        } else {
            all_members.into_iter().filter(|m| !m.is_hidden).collect()
        };

        let visible_members_count = i64::from((members_total_i32 - hidden_i32).max(0));
        let hidden_members_count = i64::from(hidden_i32.max(0));
        let total_members_online = i64::from(members_total_i32.max(0));

        let (spiders_online, guests_online) = match guest_display_mode {
            GuestDisplayMode::Hide => (0, 0),
            GuestDisplayMode::Label => {
                (i64::from(spiders_i32.max(0)), i64::from(guests_i32.max(0)))
            }
        };

        Ok(OnlineSnapshot {
            members: visible_members,
            visible_members_count,
            hidden_members_count,
            total_members_online,
            spiders_online,
            guests_online,
            peak_today_members,
            peak_today_at,
            peak_ever_members,
            peak_ever_at,
        })
    }

    /// Loads detailed Who's Online rows for `/who`, strictly RBAC-filtering board/topic locations.
    #[allow(clippy::too_many_arguments)]
    pub async fn list_who_online(
        pool: &PgPool,
        viewer_is_staff: bool,
        allowed_board_ids: &[BoardId],
        guest_display_mode: GuestDisplayMode,
        spider_label: &str,
        unknown_label: &str,
        filter: &str,
        window_minutes: i32,
    ) -> Result<Vec<WhoOnlineRow>, DbError> {
        let mins = window_minutes.clamp(1, 1440);
        let allowed_set: HashSet<i64> = allowed_board_ids.iter().map(|b| b.0).collect();

        let rows: Vec<WhoDbRow> = sqlx::query_as(
            "SELECT p.user_id,
                    u.username,
                    u.display_name,
                    g.name AS group_name,
                    g.badge_color AS group_color,
                    p.is_hidden,
                    p.spider_name,
                    p.current_action,
                    p.current_board_id,
                    b.name AS board_name,
                    b.slug AS board_slug,
                    p.current_topic_id,
                    t.title AS topic_title,
                    t.slug AS topic_slug,
                    t.board_id AS topic_board_id,
                    (t.id IS NOT NULL AND t.deleted_at IS NULL AND t.is_approved = TRUE) AS topic_visible,
                    p.last_seen_at
             FROM online_presence p
             LEFT JOIN users u ON u.id = p.user_id
             LEFT JOIN groups g ON g.id = u.primary_group_id
             LEFT JOIN boards b ON b.id = p.current_board_id
             LEFT JOIN topics t ON t.id = p.current_topic_id
             WHERE p.last_seen_at >= NOW() - make_interval(mins => $1)
               AND (p.user_id IS NULL OR (u.status = 'active' AND u.is_bot = FALSE))
             ORDER BY (p.user_id IS NOT NULL) DESC, p.last_seen_at DESC
             LIMIT 250",
        )
        .bind(mins)
        .fetch_all(pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let (location_label, location_url) = format_rbac_location(&r, &allowed_set);
            let (kind, display_name) = if r.user_id.is_some() {
                if r.is_hidden && !viewer_is_staff {
                    continue;
                }
                if filter == "guests" {
                    continue;
                }
                (
                    "member".to_string(),
                    r.display_name
                        .or_else(|| r.username.clone())
                        .unwrap_or_else(|| "Member".to_string()),
                )
            } else {
                if guest_display_mode == GuestDisplayMode::Hide {
                    continue;
                }
                if filter == "members" {
                    continue;
                }
                if let Some(sp) = r.spider_name.as_deref() {
                    let label = if sp.is_empty() { spider_label } else { sp };
                    ("spider".to_string(), label.to_string())
                } else {
                    ("guest".to_string(), unknown_label.to_string())
                }
            };

            out.push(WhoOnlineRow {
                kind,
                user_id: r.user_id,
                username: r.username,
                display_name,
                group_name: r.group_name,
                group_color: r.group_color,
                is_hidden: r.is_hidden,
                location_label,
                location_url,
                last_seen_at: r.last_seen_at,
            });
        }

        Ok(out)
    }

    /// Returns the subset of `user_ids` currently online and visible to the viewer.
    pub async fn online_user_ids(
        pool: &PgPool,
        user_ids: &[i64],
        viewer_is_staff: bool,
        viewer_user_id: Option<UserId>,
        window_minutes: i32,
    ) -> Result<HashSet<i64>, DbError> {
        if user_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let mins = window_minutes.clamp(1, 1440);
        let rows: Vec<(i64, bool)> = sqlx::query_as(
            "SELECT p.user_id, p.is_hidden
             FROM online_presence p
             JOIN users u ON u.id = p.user_id
             WHERE p.user_id = ANY($1)
               AND u.status = 'active'
               AND p.last_seen_at >= NOW() - make_interval(mins => $2)",
        )
        .bind(user_ids)
        .bind(mins)
        .fetch_all(pool)
        .await?;

        let self_id = viewer_user_id.map(|u| u.0);
        let mut set = HashSet::new();
        for (uid, is_hidden) in rows {
            if !is_hidden || viewer_is_staff || self_id == Some(uid) {
                set.insert(uid);
            }
        }
        Ok(set)
    }

    /// Loads active members/guests/spiders currently viewing a specific board or topic
    /// within the last `window_minutes` minutes, respecting `is_hidden` and `guest_mode`.
    pub async fn load_scope_viewers(
        pool: &PgPool,
        board_id: Option<BoardId>,
        topic_id: Option<TopicId>,
        viewer_is_staff: bool,
        guest_mode: GuestDisplayMode,
        window_minutes: i32,
    ) -> Result<ScopeViewersSnapshot, DbError> {
        let win = window_minutes.clamp(1, 1440);
        let (scope_col, scope_id) = if let Some(tid) = topic_id {
            ("op.current_topic_id", tid.0)
        } else if let Some(bid) = board_id {
            ("op.current_board_id", bid.0)
        } else {
            return Ok(ScopeViewersSnapshot {
                members: Vec::new(),
                visible_members_count: 0,
                hidden_members_count: 0,
                spiders_online: 0,
                guests_online: 0,
            });
        };

        let members_sql = format!(
            "SELECT op.user_id, u.username, u.display_name,
                    g.name AS group_name, g.badge_color AS group_color,
                    op.is_hidden, op.last_seen_at
             FROM online_presence op
             JOIN users u ON u.id = op.user_id
             LEFT JOIN groups g ON g.id = u.primary_group_id
             WHERE op.user_id IS NOT NULL
               AND {scope_col} = $1
               AND op.last_seen_at >= NOW() - make_interval(mins => $2)
               AND u.status = 'active'
               AND NOT u.is_bot
             ORDER BY op.last_seen_at DESC, u.display_name ASC
             LIMIT 100"
        );
        let all_members = sqlx::query_as::<_, OnlineMemberEntry>(sqlx::AssertSqlSafe(members_sql))
            .bind(scope_id)
            .bind(win)
            .fetch_all(pool)
            .await?;

        let mut visible = Vec::new();
        let mut hidden_cnt = 0i64;
        for m in all_members {
            if m.is_hidden {
                hidden_cnt += 1;
                if viewer_is_staff {
                    visible.push(m);
                }
            } else {
                visible.push(m);
            }
        }
        let visible_cnt = i64::try_from(visible.len()).unwrap_or(0);

        let (spiders_online, guests_online) = if guest_mode == GuestDisplayMode::Label {
            let counts_sql = format!(
                "SELECT
                    COUNT(*) FILTER (WHERE op.user_id IS NULL AND op.spider_name IS NOT NULL)::bigint,
                    COUNT(*) FILTER (WHERE op.user_id IS NULL AND op.spider_name IS NULL)::bigint
                 FROM online_presence op
                 WHERE {scope_col} = $1
                   AND op.last_seen_at >= NOW() - make_interval(mins => $2)"
            );
            sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe(counts_sql))
                .bind(scope_id)
                .bind(win)
                .fetch_one(pool)
                .await?
        } else {
            (0, 0)
        };

        Ok(ScopeViewersSnapshot {
            members: visible,
            visible_members_count: visible_cnt,
            hidden_members_count: hidden_cnt,
            spiders_online,
            guests_online,
        })
    }
}

fn format_rbac_location(r: &WhoDbRow, allowed_boards: &HashSet<i64>) -> (String, Option<String>) {
    if let (Some(tid), Some(title), Some(tbid)) = (
        r.current_topic_id,
        r.topic_title.as_deref(),
        r.topic_board_id,
    ) {
        if r.topic_visible && allowed_boards.contains(&tbid) {
            let slug = r.topic_slug.as_deref().unwrap_or("");
            let path = if slug.is_empty() {
                format!("/topics/{tid}")
            } else {
                format!("/topics/{tid}-{slug}")
            };
            return (format!("Viewing topic: {title}"), Some(path));
        }
        return ("Viewing the forum".to_string(), None);
    }

    if let (Some(bid), Some(bname)) = (r.current_board_id, r.board_name.as_deref()) {
        if allowed_boards.contains(&bid) {
            let slug = r.board_slug.as_deref().unwrap_or("");
            let path = if slug.is_empty() {
                format!("/boards/{bid}")
            } else {
                format!("/boards/{bid}-{slug}")
            };
            return (format!("Browsing board: {bname}"), Some(path));
        }
        return ("Viewing the forum".to_string(), None);
    }

    match r.current_action.as_str() {
        "index" => ("Viewing Board Index".to_string(), Some("/".to_string())),
        "who" => ("Viewing Who's Online".to_string(), Some("/who".to_string())),
        "activity" => (
            "Viewing Activity Statistics".to_string(),
            Some("/plugins/activity".to_string()),
        ),
        "recent" => (
            "Viewing Recent Posts".to_string(),
            Some("/recent".to_string()),
        ),
        "unread" => (
            "Viewing Unread Posts".to_string(),
            Some("/unread".to_string()),
        ),
        "search" => (
            "Searching the forum".to_string(),
            Some("/search".to_string()),
        ),
        "members" => (
            "Viewing Member List".to_string(),
            Some("/members".to_string()),
        ),
        "profile" => ("Viewing a member profile".to_string(), None),
        "messages" => ("Checking Private Messages".to_string(), None),
        "login" => ("Signing in".to_string(), None),
        _ => ("Viewing the forum".to_string(), None),
    }
}

fn truncate_action(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "index"
    } else if trimmed.len() > 32 {
        &trimmed[..32]
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spider_classifier_identifies_known_crawlers_only() {
        assert_eq!(
            detect_spider_name(
                "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)"
            ),
            Some("Googlebot")
        );
        assert_eq!(
            detect_spider_name(
                "Mozilla/5.0 (compatible; bingbot/2.0; +http://www.bing.com/bingbot.htm)"
            ),
            Some("Bingbot")
        );
        assert_eq!(detect_spider_name("DuckDuckBot/1.1"), Some("DuckDuckBot"));
        assert_eq!(
            detect_spider_name(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/128.0"
            ),
            None
        );
        assert_eq!(detect_spider_name(""), None);
    }
}
