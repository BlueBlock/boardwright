//! Core SSR forum handlers: Board Index, Board View, Topic View, Permalinks, Search, Recent, Members & Profiles.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

use axum::extract::{Extension, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use bw_core::rbac::{PermissionEvaluator, PermissionSnapshot};
use bw_core::read_state::{
    BoardRollupInput, effective_read_post_id, is_topic_unread, rollup_board_activity,
    rollup_board_unread, should_advance_topic_read,
};
use bw_core::search::{SearchSort, parse_search_query};
use bw_core::types::{BoardId, PostId, TopicId, UserId};
use bw_core::ux::{author_avatar_hue, author_initials, topic_inline_pages};
use bw_db::admin::AdminRepo;
use bw_db::beyond::{BacklinkRepo, SlowModeRepo, SolutionRepo, ThreadmarkRepo};
use bw_db::forum::{BoardRecord, ForumRepo};
use bw_db::media::MediaRepo;
use bw_db::moderation::ModRepo;
use bw_db::pm::PmRepo;
use bw_db::polls::PollRepo;
use bw_db::presence::{ONLINE_WINDOW_MINUTES, PresenceRepo};
use bw_db::profile::ProfileRepo;
use bw_db::read_state::ReadStateRepo;
use bw_db::settings::SiteSettings;
use bw_db::social::{IgnoreRepo, NotificationRepo, PrefixRepo, TopicWatchMode, WatchRepo};
use bw_db::tags::TagRepo;
use bw_db::users::UserRepo;
use bw_db::v14::{AnnouncementRepo, SavedSearchRepo};
use bw_db::wave2::StaffNoteRepo;
use bw_plugins::reactions::ReactionsRepo;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::auth_middleware::AuthContext;
use crate::error::WebError;
use crate::search_backend::execute_structured_search;
use crate::security_headers::CspNonce;
use crate::state::AppState;
use crate::themes::{ThemeResolutionInput, ThemeViewMeta};
use crate::url::{AppUrl, parse_id_and_slug, slugify};

pub struct ViewerContext {
    pub settings: SiteSettings,
    pub snapshot: PermissionSnapshot,
    pub allowed_boards: Vec<BoardId>,
    pub unread_badge: String,
    pub unread_pms_badge: String,
    pub unread_notifs_badge: String,
    pub mod_queue_badge: String,
    pub nav_header_links: Vec<crate::themes::NavLinkVm>,
    pub nav_footer_links: Vec<crate::themes::NavLinkVm>,
    pub nav_hidden_items: Vec<String>,
    pub sponsor_header_html: String,
    pub sponsor_footer_html: String,
    pub nav_classifieds_enabled: bool,
    pub nav_downloads_enabled: bool,
    pub nav_gallery_enabled: bool,
}

impl ViewerContext {
    #[must_use]
    pub fn evaluator(&self) -> PermissionEvaluator<'_> {
        PermissionEvaluator::new(&self.snapshot)
    }
}

/// Builds a subpath-safe absolute canonical URL (`https://.../posts/{id}`).
#[must_use]
pub(crate) fn canonical_url_for(urls: &crate::url::AppUrl, rel_path: &str) -> String {
    let base = urls.public_url.trim_end_matches('/');
    let rel = urls.url_for(rel_path);
    if !urls.base_path.is_empty() && base.ends_with(&urls.base_path) {
        let stripped = rel.strip_prefix(&urls.base_path).unwrap_or(&rel);
        format!("{base}{stripped}")
    } else {
        format!("{base}{rel}")
    }
}

/// Formats `(share_title, markdown_ref, bbcode_ref)` for a post's Share popover (`BP-062`).
#[must_use]
pub(crate) fn format_post_share_refs(
    topic_title: &str,
    ordinal: i64,
    canonical_url: &str,
) -> (String, String, String) {
    let clean_title: String = topic_title
        .chars()
        .filter(|c| !matches!(c, '\r' | '\n'))
        .collect();
    let share_title = format!("{clean_title} (#{ordinal})");
    let md_title = clean_title
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]");
    let bb_title = clean_title.replace('[', "(").replace(']', ")");
    let share_ref_md = format!("[{md_title} (#{ordinal})]({canonical_url})");
    let share_ref_bbcode = format!("[url={canonical_url}]{bb_title} (#{ordinal})[/url]");
    (share_title, share_ref_md, share_ref_bbcode)
}

pub async fn load_viewer_context(
    state: &AppState,
    auth: &AuthContext,
) -> Result<ViewerContext, WebError> {
    let (settings, mut snapshot) = state.load_site_metadata().await?;
    snapshot.allow_guest_access = state.allow_guest_access.load(Ordering::Relaxed);
    let eval = PermissionEvaluator::new(&snapshot);
    let viewer = auth.session.as_ref().map(|s| &s.identity);
    let allowed_boards = eval.allowed_boards(viewer);

    let (unread_badge, unread_pms_badge, unread_notifs_badge, mod_queue_badge) = if let Some(sess) =
        &auth.session
    {
        let uid = sess.user.user_id();
        let is_staff = sess.identity.is_staff || sess.identity.is_admin;
        let (cnt, pm_cnt, notif_cnt, mod_cnt) = tokio::try_join!(
            ReadStateRepo::unread_badge_count(
                &state.pool,
                uid,
                sess.user.read_cutoff(),
                &allowed_boards,
            ),
            PmRepo::unread_pm_count(&state.pool, uid),
            NotificationRepo::unread_count(&state.pool, uid),
            async {
                if is_staff && settings.live_updates_mod_badge {
                    ModRepo::dashboard_counts(&state.pool).await.map(|c| {
                        c.open_reports + c.unapproved_topics + c.unapproved_posts + c.pending_users
                    })
                } else {
                    Ok(0)
                }
            },
        )?;
        let fmt_cnt = |n: i64| {
            if n >= 100 {
                "99+".to_string()
            } else {
                n.max(0).to_string()
            }
        };
        (
            fmt_cnt(cnt),
            fmt_cnt(pm_cnt),
            fmt_cnt(notif_cnt),
            fmt_cnt(mod_cnt),
        )
    } else {
        (
            "0".to_string(),
            "0".to_string(),
            "0".to_string(),
            "0".to_string(),
        )
    };

    let is_auth = auth.session.is_some();
    let is_staff = auth
        .session
        .as_ref()
        .is_some_and(|s| s.identity.is_staff || s.identity.is_admin);
    let mut nav_header_links = Vec::new();
    let mut nav_footer_links = Vec::new();
    if settings.feature_custom_pages
        && let Ok(pinned) = bw_db::v159_pages::CustomPagesRepo::list_pinned_for_viewer(
            &state.pool,
            is_auth,
            is_staff,
        )
        .await
    {
        for p in pinned {
            let url = state.urls.url_for(&format!("/pages/{}", p.slug));
            if p.pin_header {
                nav_header_links.push(crate::themes::NavLinkVm {
                    label: p.title.clone(),
                    url: url.clone(),
                    open_new_tab: false,
                });
            }
            if p.pin_footer {
                nav_footer_links.push(crate::themes::NavLinkVm {
                    label: p.title,
                    url,
                    open_new_tab: false,
                });
            }
        }
    }
    let nav_cfg = bw_db::v159_pages::CustomPagesRepo::load_nav_config(&state.pool)
        .await
        .unwrap_or_default();
    for link in nav_cfg.custom_links {
        let resolved_url = if link.url.starts_with('/') {
            state.urls.url_for(&link.url)
        } else {
            link.url
        };
        let vm = crate::themes::NavLinkVm {
            label: link.label,
            url: resolved_url,
            open_new_tab: link.open_new_tab,
        };
        if link.placement == "footer" {
            nav_footer_links.push(vm);
        } else {
            nav_header_links.push(vm);
        }
    }

    let (sponsor_header_html, sponsor_footer_html) = if state.is_plugin_enabled("sponsors").await {
        tokio::join!(
            crate::plugin_ecosystem_handlers::render_visible_sponsor_slot_html(
                state, auth, "header",
            ),
            crate::plugin_ecosystem_handlers::render_visible_sponsor_slot_html(
                state, auth, "footer",
            ),
        )
    } else {
        (String::new(), String::new())
    };

    let (nav_classifieds_enabled, nav_downloads_enabled, nav_gallery_enabled) = tokio::join!(
        state.is_plugin_enabled("classifieds"),
        state.is_plugin_enabled("downloads"),
        state.is_plugin_enabled("gallery"),
    );

    Ok(ViewerContext {
        settings,
        snapshot,
        allowed_boards,
        unread_badge,
        unread_pms_badge,
        unread_notifs_badge,
        mod_queue_badge,
        nav_header_links,
        nav_footer_links,
        nav_hidden_items: nav_cfg.hidden_items,
        sponsor_header_html,
        sponsor_footer_html,
        nav_classifieds_enabled,
        nav_downloads_enabled,
        nav_gallery_enabled,
    })
}

#[derive(Debug, Serialize)]
pub struct SiteChrome {
    pub name: String,
    pub tagline: String,
}

#[derive(Debug, Serialize)]
pub struct PaginationMeta {
    pub page: i64,
    pub total_pages: i64,
    pub base_url: String,
    pub pages: Vec<i64>,
}

#[derive(Debug, Deserialize)]
pub struct PageQuery {
    pub page: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TopicViewQuery {
    pub page: Option<String>,
    pub reader: Option<String>,
    pub gallery: Option<String>,
    pub author: Option<String>,
    pub q: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct BoardViewQuery {
    pub page: Option<String>,
    pub prefix: Option<String>,
    pub sort: Option<String>,
    pub filter: Option<String>,
    pub show_hidden: Option<String>,
    pub classified_status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub q: Option<String>,
    pub board: Option<String>,
    pub author: Option<String>,
    pub after: Option<String>,
    pub before: Option<String>,
    pub title_only: Option<String>,
    pub sort: Option<String>,
    pub min_rating: Option<String>,
    pub page: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MemberQuery {
    pub q: Option<String>,
    pub sort: Option<String>,
    pub filter: Option<String>,
    pub page: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ProfileTabQuery {
    pub tab: Option<String>,
    pub page: Option<String>,
    pub view: Option<String>,
}

pub fn build_pagination_meta(
    base_url: String,
    requested_page: i64,
    total_items: i64,
    per_page: i32,
) -> PaginationMeta {
    let per = i64::from(per_page.max(1));
    let total_pages = (total_items.max(0) + per - 1) / per;
    let total_pages = total_pages.max(1);
    let page = requested_page.clamp(1, total_pages);

    let start = (page - 2).max(1);
    let end = (page + 2).min(total_pages);
    let mut pages = Vec::new();
    for p in start..=end {
        pages.push(p);
    }

    PaginationMeta {
        page,
        total_pages,
        base_url,
        pages,
    }
}

pub fn parse_page_num(raw: Option<&str>) -> i64 {
    raw.and_then(|s| s.trim().parse::<i64>().ok())
        .map_or(1, |n| n.max(1))
}

#[must_use]
pub fn resource_path(kind: &str, id: i64, slug: &str) -> String {
    if slug.is_empty() {
        format!("/{kind}/{id}")
    } else {
        format!("/{kind}/{id}-{slug}")
    }
}

pub fn redirect_permanent_if_stale_slug(
    urls: &AppUrl,
    kind: &str,
    id: i64,
    supplied_slug: Option<&str>,
    canonical_slug: &str,
    page: Option<i64>,
) -> Option<Response> {
    let stale = if canonical_slug.is_empty() {
        supplied_slug.is_some()
    } else {
        supplied_slug != Some(canonical_slug)
    };
    if !stale {
        return None;
    }
    let mut target = urls.url_for(&resource_path(kind, id, canonical_slug));
    if let Some(p) = page
        && p > 1
    {
        target.push_str(&format!("?page={p}"));
    }
    Some((StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, target)]).into_response())
}

pub fn resolve_page_theme(
    state: &AppState,
    ctx: &ViewerContext,
    auth: &AuthContext,
    preview_theme: Option<&str>,
    preview_scheme: Option<&str>,
    board: Option<&BoardRecord>,
) -> ThemeViewMeta {
    let themes = state.themes.load();
    let mut theme = themes.resolve_theme(&ThemeResolutionInput {
        is_admin_route: false,
        viewer_is_admin: auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
        preview_theme,
        preview_scheme,
        board_override_theme: board.and_then(|b| b.override_theme_id.as_deref()),
        board_lock_override: board.is_some_and(|b| b.lock_override_theme),
        user_theme: auth
            .session
            .as_ref()
            .and_then(|s| s.user.theme_id.as_deref()),
        user_color_scheme: auth
            .session
            .as_ref()
            .and_then(|s| s.user.color_scheme.as_deref()),
        allow_user_selection: ctx.settings.theme_allow_user_selection,
        site_default_theme: &ctx.settings.theme_default_id,
        site_default_scheme: &ctx.settings.theme_default_color_scheme,
    });
    state.attach_dev_switcher(&mut theme, Some(auth));
    theme.live = build_live_chrome_meta(ctx, auth);
    theme
}

pub fn build_live_chrome_meta(
    ctx: &ViewerContext,
    auth: &AuthContext,
) -> crate::themes::LiveChromeMeta {
    let user_raw_mode = auth
        .session
        .as_ref()
        .map_or("banner", |s| s.user.live_updates_mode.as_str());
    let effective_mode = if !ctx.settings.live_updates_enabled {
        "off"
    } else if user_raw_mode == "auto" && !ctx.settings.live_updates_auto_load {
        "banner"
    } else {
        user_raw_mode
    };
    let user_desktop_notifs = ctx.settings.live_updates_enabled
        && ctx.settings.live_updates_desktop_notifications
        && effective_mode != "off"
        && auth
            .session
            .as_ref()
            .is_some_and(|s| s.user.desktop_notifications);
    crate::themes::LiveChromeMeta {
        enabled: ctx.settings.live_updates_enabled && effective_mode != "off",
        mode: effective_mode.to_string(),
        auto_load_allowed: ctx.settings.live_updates_enabled && ctx.settings.live_updates_auto_load,
        presence_refresh: ctx.settings.live_updates_enabled
            && ctx.settings.live_updates_presence_refresh
            && effective_mode != "off",
        popovers_enabled: ctx.settings.live_updates_popovers,
        desktop_notifs_enabled: ctx.settings.live_updates_enabled
            && ctx.settings.live_updates_desktop_notifications,
        user_desktop_notifs,
        mod_badge_enabled: ctx.settings.live_updates_mod_badge,
        mod_queue_badge: ctx.mod_queue_badge.clone(),
        unread_badge: ctx.unread_badge.clone(),
        unread_pms_badge: ctx.unread_pms_badge.clone(),
        unread_notifs_badge: ctx.unread_notifs_badge.clone(),
        visual_composer_enabled: ctx.settings.feature_visual_composer,
        mentions_enabled: ctx.settings.feature_mentions,
        maintenance_mode: ctx.settings.maintenance_mode,
        nav_header_links: ctx.nav_header_links.clone(),
        nav_footer_links: ctx.nav_footer_links.clone(),
        nav_hide_recent: ctx.nav_hidden_items.iter().any(|x| x == "recent"),
        nav_hide_search: ctx.nav_hidden_items.iter().any(|x| x == "search"),
        nav_hide_members: ctx.nav_hidden_items.iter().any(|x| x == "members"),
        nav_hide_watched: ctx.nav_hidden_items.iter().any(|x| x == "watched"),
        sponsor_header_html: ctx.sponsor_header_html.clone(),
        sponsor_footer_html: ctx.sponsor_footer_html.clone(),
        nav_classifieds_enabled: ctx.nav_classifieds_enabled,
        nav_downloads_enabled: ctx.nav_downloads_enabled,
        nav_gallery_enabled: ctx.nav_gallery_enabled,
    }
}

pub fn fmt_time(ts: DateTime<Utc>) -> (String, String) {
    (ts.to_rfc3339(), ts.format("%Y-%m-%d %H:%M UTC").to_string())
}

pub fn human_size(bytes: i64) -> String {
    let b = bytes.max(0);
    if b < 1024 {
        format!("{b} B")
    } else if b < 1024 * 1024 {
        format!("{} KB", b / 1024)
    } else {
        format!("{:.1} MB", (b as f64) / (1024.0 * 1024.0))
    }
}

pub fn effective_posts_per_page(auth: &AuthContext, settings: &SiteSettings) -> i32 {
    auth.session
        .as_ref()
        .and_then(|s| s.user.posts_per_page)
        .unwrap_or(settings.posts_per_page)
        .clamp(5, 100)
}

async fn load_jump_boards_vm(
    state: &AppState,
    allowed_set: &HashSet<BoardId>,
) -> Vec<serde_json::Value> {
    let Ok((cats, all_boards)) = ForumRepo::list_categories_and_boards(&state.pool).await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for cat in cats {
        let mut items = Vec::new();
        for b in all_boards.iter().filter(|b| {
            b.category_id == cat.id
                && b.redirect_url.is_none()
                && allowed_set.contains(&BoardId(b.id))
        }) {
            let prefix = if b.parent_board_id.is_some() {
                "↳ "
            } else {
                ""
            };
            items.push(serde_json::json!({
                "id": b.id,
                "name": format!("{prefix}{}", b.name),
                "slug": b.slug,
                "url": state.urls.url_for(&resource_path("boards", b.id, &b.slug)),
            }));
        }
        if !items.is_empty() {
            out.push(serde_json::json!({
                "category": cat.name,
                "boards": items,
            }));
        }
    }
    out
}

pub fn resolve_mini_avatar_url(
    urls: &AppUrl,
    hide_avatars: bool,
    author_id: Option<i64>,
    has_uploaded: bool,
    external_url: Option<&str>,
) -> Option<String> {
    if hide_avatars {
        return None;
    }
    if has_uploaded && let Some(uid) = author_id {
        return Some(urls.url_for(&format!("/avatars/{uid}")));
    }
    external_url
        .map(str::trim)
        .filter(|u| !u.is_empty() && (u.starts_with("https://") || u.starts_with('/')))
        .map(ToOwned::to_owned)
}

pub fn load_toolbar_smileys_json(
    urls: &AppUrl,
    smileys: &[bw_db::admin::SmileyRecord],
) -> Vec<serde_json::Value> {
    smileys
        .iter()
        .filter(|s| s.show_in_toolbar)
        .map(|s| {
            serde_json::json!({
                "code": s.code,
                "description": if s.description.is_empty() { s.code.clone() } else { s.description.clone() },
                "url": urls.url_for(&format!("/assets/smileys/{}", s.filename)),
            })
        })
        .collect()
}

pub fn scope_viewers_to_json(
    urls: &AppUrl,
    snap: &bw_db::presence::ScopeViewersSnapshot,
    settings: &SiteSettings,
) -> serde_json::Value {
    let members: Vec<serde_json::Value> = snap
        .members
        .iter()
        .map(|m| {
            serde_json::json!({
                "user_id": m.user_id,
                "display_name": m.display_name,
                "is_hidden": m.is_hidden,
                "url": urls.url_for(&resource_path("users", m.user_id, &m.username)),
            })
        })
        .collect();
    serde_json::json!({
        "members": members,
        "visible_members_count": snap.visible_members_count,
        "hidden_members_count": snap.hidden_members_count,
        "spiders_online": snap.spiders_online,
        "guests_online": snap.guests_online,
        "show_guests": settings.guest_display_mode == bw_db::settings::GuestDisplayMode::Label,
        "spider_label": settings.guest_display_spider_label,
        "unknown_label": settings.guest_display_unknown_label,
        "window_minutes": ONLINE_WINDOW_MINUTES,
    })
}

#[derive(Debug, Serialize)]
struct LastPostVm {
    post_url: String,
    topic_title: String,
    author_name: String,
    author_url: Option<String>,
    author_avatar_url: Option<String>,
    author_initials: String,
    author_hue: u16,
    show_avatar: bool,
    created_iso: String,
    created_label: String,
}

#[derive(Debug, Serialize)]
struct SubboardVm {
    id: i64,
    name: String,
    url: String,
    topic_count: i32,
    post_count: i32,
    has_unread: bool,
}

#[derive(Debug, Serialize)]
struct BoardRowVm {
    id: i64,
    name: String,
    url: String,
    description: String,
    redirect_url: Option<String>,
    feed_url: Option<String>,
    topic_count: i32,
    post_count: i32,
    has_unread: bool,
    has_direct_unread: bool,
    subboards: Vec<SubboardVm>,
    last_post: Option<LastPostVm>,
}

#[derive(Debug, Serialize)]
struct CategoryVm {
    id: i64,
    name: String,
    is_collapsed_default: bool,
    boards: Vec<BoardRowVm>,
}

#[derive(Debug, Serialize)]
struct StatsVm {
    total_topics: i64,
    total_posts: i64,
    total_members: i64,
    newest_member_name: Option<String>,
    newest_member_url: Option<String>,
}

pub async fn board_index_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Html<String>, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let allowed_set: HashSet<BoardId> = ctx.allowed_boards.iter().copied().collect();
    let show_stats = auth.session.is_some()
        || (ctx.settings.allow_guest_access && !ctx.settings.hide_stats_from_guests);

    let cats_boards_fut = ForumRepo::list_categories_and_boards(&state.pool);
    let last_posts_fut = ForumRepo::load_board_last_posts(&state.pool, &ctx.allowed_boards);
    let unread_fut = async {
        if let Some(sess) = &auth.session {
            ReadStateRepo::board_unread_flags(
                &state.pool,
                sess.user.user_id(),
                sess.user.read_cutoff(),
                &ctx.allowed_boards,
            )
            .await
        } else {
            Ok(HashSet::new())
        }
    };
    let stats_fut = async {
        if show_stats {
            ForumRepo::load_forum_stats(&state.pool).await.map(Some)
        } else {
            Ok(None)
        }
    };
    let activity_fut = async {
        if show_stats && state.is_plugin_enabled("activity").await {
            let allowed_ids: Vec<i64> = ctx.allowed_boards.iter().map(|b| b.0).collect();
            bw_plugins::activity::ActivityRepo::load_panel_summary(&state.pool, &allowed_ids, 14)
                .await
                .ok()
        } else {
            None
        }
    };
    let viewer_is_staff_idx = auth
        .session
        .as_ref()
        .is_some_and(|s| s.identity.is_staff || s.identity.is_admin);
    let online_fut = async {
        if show_stats {
            PresenceRepo::load_online_snapshot(
                &state.pool,
                viewer_is_staff_idx,
                ctx.settings.guest_display_mode,
                ONLINE_WINDOW_MINUTES,
            )
            .await
            .ok()
        } else {
            None
        }
    };

    let (try_res, activity_panel, online_snap) = tokio::join!(
        async { tokio::try_join!(cats_boards_fut, last_posts_fut, unread_fut, stats_fut) },
        activity_fut,
        online_fut
    );
    let ((cats, all_boards), last_posts, direct_unread, forum_stats) = try_res?;

    let visible_boards: Vec<&BoardRecord> = all_boards
        .iter()
        .filter(|b| allowed_set.contains(&BoardId(b.id)))
        .collect();

    let board_parents: Vec<(BoardId, Option<BoardId>)> = visible_boards
        .iter()
        .map(|b| (BoardId(b.id), b.parent_board_id.map(BoardId)))
        .collect();
    let rolled_unread = rollup_board_unread(&board_parents, &direct_unread);

    let rollup_inputs: Vec<BoardRollupInput> = visible_boards
        .iter()
        .map(|b| {
            let lp = last_posts.get(&BoardId(b.id));
            BoardRollupInput {
                id: BoardId(b.id),
                parent_id: b.parent_board_id.map(BoardId),
                is_redirect: b.redirect_url.is_some(),
                topic_count: b.topic_count,
                post_count: b.post_count,
                last_post_id: lp.map(|p| p.post_id),
                last_post_ts_secs: lp.map(|p| p.created_at.timestamp()),
            }
        })
        .collect();
    let rolled_activity = rollup_board_activity(&rollup_inputs);
    let hide_avatars = auth.session.as_ref().is_some_and(|s| s.user.hide_avatars);

    let max_visible_post_id = last_posts.values().map(|p| p.post_id).max().unwrap_or(0);

    let mut subboards_by_parent: HashMap<i64, Vec<SubboardVm>> = HashMap::new();
    for b in &visible_boards {
        if let Some(pid) = b.parent_board_id {
            let sub_act = rolled_activity
                .get(&BoardId(b.id))
                .copied()
                .unwrap_or_default();
            subboards_by_parent
                .entry(pid)
                .or_default()
                .push(SubboardVm {
                    id: b.id,
                    name: b.name.clone(),
                    url: state.urls.url_for(&resource_path("boards", b.id, &b.slug)),
                    topic_count: sub_act.topic_count,
                    post_count: sub_act.post_count,
                    has_unread: b.redirect_url.is_none() && rolled_unread.contains(&BoardId(b.id)),
                });
        }
    }

    let mut categories_vm = Vec::new();
    for cat in cats {
        let mut board_vms = Vec::new();
        for b in visible_boards
            .iter()
            .filter(|b| b.category_id == cat.id && b.parent_board_id.is_none())
        {
            let is_redirect = b.redirect_url.is_some();
            let act = rolled_activity
                .get(&BoardId(b.id))
                .copied()
                .unwrap_or_default();
            let last_post = if is_redirect {
                None
            } else {
                let src_bid = act.latest_source_board_id.unwrap_or(BoardId(b.id));
                last_posts.get(&src_bid).map(|lp| {
                    let (created_iso, created_label) = fmt_time(lp.created_at);
                    LastPostVm {
                        post_url: state.urls.url_for(&format!("/posts/{}", lp.post_id)),
                        topic_title: lp.topic_title.clone(),
                        author_name: lp.author_name_snapshot.clone(),
                        author_url: lp
                            .author_id
                            .map(|uid| state.urls.url_for(&resource_path("users", uid, ""))),
                        author_avatar_url: resolve_mini_avatar_url(
                            &state.urls,
                            hide_avatars,
                            lp.author_id,
                            lp.author_has_uploaded_avatar,
                            lp.author_avatar_url.as_deref(),
                        ),
                        author_initials: author_initials(&lp.author_name_snapshot),
                        author_hue: author_avatar_hue(&lp.author_name_snapshot),
                        show_avatar: !hide_avatars,
                        created_iso,
                        created_label,
                    }
                })
            };
            board_vms.push(BoardRowVm {
                id: b.id,
                name: b.name.clone(),
                url: b
                    .redirect_url
                    .clone()
                    .unwrap_or_else(|| state.urls.url_for(&resource_path("boards", b.id, &b.slug))),
                description: b.description.clone(),
                redirect_url: b.redirect_url.clone(),
                feed_url: if is_redirect {
                    None
                } else {
                    Some(state.urls.url_for(&format!("/boards/{}/feed", b.id)))
                },
                topic_count: if is_redirect { 0 } else { act.topic_count },
                post_count: if is_redirect { 0 } else { act.post_count },
                has_unread: !is_redirect && rolled_unread.contains(&BoardId(b.id)),
                has_direct_unread: !is_redirect && direct_unread.contains(&BoardId(b.id)),
                subboards: subboards_by_parent.remove(&b.id).unwrap_or_default(),
                last_post,
            });
        }
        if !board_vms.is_empty() {
            categories_vm.push(CategoryVm {
                id: cat.id,
                name: cat.name,
                is_collapsed_default: cat.is_collapsed_default,
                boards: board_vms,
            });
        }
    }

    let stats_vm = forum_stats.map(|s| StatsVm {
        total_topics: s.total_topics,
        total_posts: s.total_posts,
        total_members: s.total_members,
        newest_member_url: s
            .newest_member_id
            .map(|id| state.urls.url_for(&resource_path("users", id, ""))),
        newest_member_name: s.newest_member_name,
    });

    let online_vm = online_snap.as_ref().map(|snap| {
        crate::plugin_handlers::build_online_snapshot_vm(
            &state,
            snap,
            &ctx.settings,
            viewer_is_staff_idx,
        )
    });
    let announcements = AnnouncementRepo::list_active_for_scope(&state.pool, None).await?;
    let theme = resolve_page_theme(
        &state,
        &ctx,
        &auth,
        params.get("preview_theme").map(String::as_str),
        params.get("preview_scheme").map(String::as_str),
        None,
    );
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/board_index.html",
        serde_json::json!({
            "site": SiteChrome {
                name: ctx.settings.site_name,
                tagline: "Classic High-Density Bulletin Board".to_string(),
            },
            "theme": theme,
            "page_title": "Board Index",
            "announcements": announcements,
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
            "viewer_is_staff": viewer_is_staff_idx,
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "categories": categories_vm,
            "stats": stats_vm,
            "online": online_vm,
            "activity_panel": activity_panel,
            "max_visible_post_id": max_visible_post_id,
        }),
    )?;

    Ok(Html(html))
}

#[derive(Debug, Serialize)]
struct InlinePageVm {
    num: Option<i64>,
    url: Option<String>,
}

#[derive(Debug, Serialize)]
struct TopicRowVm {
    id: i64,
    title: String,
    url: String,
    unread_url: String,
    author_name: String,
    is_sticky: bool,
    is_locked: bool,
    is_unread: bool,
    unread_count: i64,
    unread_count_label: String,
    is_solved: bool,
    has_poll: bool,
    has_attachments: bool,
    has_participated: bool,
    inline_pages: Vec<InlinePageVm>,
    prefix_name: Option<String>,
    prefix_color: Option<String>,
    prefix_url: Option<String>,
    reply_count: i32,
    view_count: i64,
    rating_avg_label: String,
    rating_count: i32,
    created_iso: String,
    created_label: String,
    last_post_iso: String,
    last_post_label: String,
    last_post_url: Option<String>,
    last_post_author_name: Option<String>,
    last_post_author_url: Option<String>,
    last_post_author_avatar_url: Option<String>,
    last_post_author_initials: String,
    last_post_author_hue: u16,
    show_avatar: bool,
    classified: Option<serde_json::Value>,
}

pub async fn board_view_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Path(id_and_slug): Path<String>,
    Query(q): Query<BoardViewQuery>,
) -> Result<Response, WebError> {
    let Some((raw_id, supplied_slug)) = parse_id_and_slug(&id_and_slug) else {
        return Err(WebError::NotFound("Board not found".to_string()));
    };
    let board_id = BoardId(raw_id);
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let viewer = auth.session.as_ref().map(|s| &s.identity);

    // Enforce board.view BEFORE canonical slug redirect so private board titles never leak!
    if !eval.can_board(viewer, "board.view", board_id) {
        return Err(WebError::NotFound("Board not found".to_string()));
    }
    let Some(board) = ForumRepo::get_board(&state.pool, board_id).await? else {
        return Err(WebError::NotFound("Board not found".to_string()));
    };

    let req_page = parse_page_num(q.page.as_deref());
    if let Some(redir) = redirect_permanent_if_stale_slug(
        &state.urls,
        "boards",
        board.id,
        supplied_slug,
        &board.slug,
        Some(req_page),
    ) {
        return Ok(redir);
    }

    let sort = match q.sort.as_deref() {
        Some("created") => "created",
        Some("replies") => "replies",
        Some("views") => "views",
        Some("rating") => "rating",
        Some("title") => "title",
        _ => "last_post",
    };
    let filter = match q.filter.as_deref() {
        Some("unread") => "unread",
        Some("mine") => "mine",
        Some("unanswered") => "unanswered",
        Some("polls") => "polls",
        Some("solved") => "solved",
        Some("unsolved") => "unsolved",
        _ => "all",
    };
    let prefix_id_filter = q.prefix.as_deref().and_then(|s| s.parse::<i64>().ok());
    let show_hidden = q.show_hidden.as_deref() == Some("1");

    let total_topics = i64::from(board.topic_count.max(0));
    let board_base_url = state
        .urls
        .url_for(&resource_path("boards", board.id, &board.slug));
    let pagination = build_pagination_meta(
        board_base_url.clone(),
        req_page,
        total_topics,
        ctx.settings.topics_per_page,
    );
    let offset = (pagination.page - 1) * i64::from(ctx.settings.topics_per_page);
    let per_page = i64::from(ctx.settings.topics_per_page);
    let use_fast_path = auth.session.is_none()
        && prefix_id_filter.is_none()
        && sort == "last_post"
        && filter == "all";

    let (topics, child_boards, board_prefixes, is_board_watched) = tokio::try_join!(
        async {
            if use_fast_path {
                ForumRepo::list_board_topics(&state.pool, board_id, per_page, offset).await
            } else {
                ForumRepo::list_board_topics_filtered(
                    &state.pool,
                    board_id,
                    auth.session.as_ref().map(|s| s.user.user_id()),
                    prefix_id_filter,
                    sort,
                    filter,
                    show_hidden,
                    per_page,
                    offset,
                )
                .await
            }
        },
        ForumRepo::list_child_boards(&state.pool, board_id),
        PrefixRepo::list_board_prefixes(&state.pool, board_id),
        async {
            if let Some(ref sess) = auth.session {
                WatchRepo::is_board_subscribed(&state.pool, sess.user.user_id(), board_id).await
            } else {
                Ok(false)
            }
        },
    )?;

    let prefix_map: HashMap<i64, (String, Option<String>)> = board_prefixes
        .iter()
        .map(|p| (p.id, (p.name.clone(), p.badge_color.clone())))
        .collect();
    let prefixes_vm: Vec<serde_json::Value> = board_prefixes
        .iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "name": p.name,
                "badge_color": p.badge_color,
                "url": format!("{board_base_url}?prefix={}", p.id),
                "active": prefix_id_filter == Some(p.id),
            })
        })
        .collect();

    let allowed_set: HashSet<BoardId> = ctx.allowed_boards.iter().copied().collect();
    let subboards_raw: Vec<BoardRecord> = child_boards
        .into_iter()
        .filter(|b| allowed_set.contains(&BoardId(b.id)))
        .collect();

    let (board_cutoff, topic_read_map, topic_unread_counts, sub_unread) = if let Some(sess) =
        &auth.session
    {
        let uid = sess.user.user_id();
        let bc = ReadStateRepo::get_board_cutoff(&state.pool, uid, board_id).await?;
        let tids: Vec<TopicId> = topics.iter().map(|t| TopicId(t.id)).collect();
        let trm = ReadStateRepo::list_topic_read_map(&state.pool, uid, &tids).await?;
        let tuc =
            ReadStateRepo::topic_unread_counts(&state.pool, uid, sess.user.read_cutoff(), &tids)
                .await?;
        let sub_ids: Vec<BoardId> = subboards_raw.iter().map(|s| BoardId(s.id)).collect();
        let su =
            ReadStateRepo::board_unread_flags(&state.pool, uid, sess.user.read_cutoff(), &sub_ids)
                .await?;
        (bc, trm, tuc, su)
    } else {
        (None, HashMap::new(), HashMap::new(), HashSet::new())
    };

    let subboard_vms: Vec<serde_json::Value> = subboards_raw
        .into_iter()
        .map(|s| {
            serde_json::json!({
                "id": s.id,
                "name": s.name,
                "description": s.description,
                "url": state.urls.url_for(&resource_path("boards", s.id, &s.slug)),
                "topic_count": s.topic_count,
                "post_count": s.post_count,
                "has_unread": sub_unread.contains(&BoardId(s.id)),
            })
        })
        .collect();

    let (
        enable_solutions,
        solved_set,
        enable_topic_ratings,
        rating_map,
        last_post_map,
        attach_topic_set,
        participated_set,
    ) = {
        let tids_i64: Vec<i64> = topics.iter().map(|t| t.id).collect();
        let last_pids: Vec<PostId> = topics
            .iter()
            .filter_map(|t| t.last_post_id.map(PostId))
            .collect();
        let viewer_uid = auth.session.as_ref().map(|s| s.user.user_id());
        tokio::try_join!(
            SolutionRepo::board_solutions_enabled(&state.pool, board_id),
            SolutionRepo::solved_topic_ids(&state.pool, &tids_i64),
            bw_db::v15::TopicRatingRepo::is_enabled_for_board(&state.pool, board_id),
            bw_db::v15::TopicRatingRepo::load_topic_summaries(&state.pool, &tids_i64),
            ForumRepo::load_topic_last_posts(&state.pool, &last_pids),
            ForumRepo::load_topic_attachment_flags(&state.pool, &tids_i64),
            async {
                if let Some(uid) = viewer_uid {
                    ForumRepo::load_user_participated_topics(&state.pool, uid, &tids_i64).await
                } else {
                    Ok(HashSet::new())
                }
            },
        )?
    };
    let enable_solutions = ctx.settings.feature_solutions && enable_solutions;
    let enable_topic_ratings = ctx.settings.feature_topic_ratings && enable_topic_ratings;
    let classified_board_cfg = if state.is_plugin_enabled("classifieds").await {
        bw_plugins::classifieds::ClassifiedsRepo::get_board_config(&state.pool, board_id)
            .await
            .ok()
            .flatten()
            .filter(|c| c.enabled)
    } else {
        None
    };
    let active_classified_status = q
        .classified_status
        .as_deref()
        .and_then(bw_plugins::classifieds::normalize_status);
    let classified_map = if classified_board_cfg.is_some() {
        let tids_i64: Vec<i64> = topics.iter().map(|t| t.id).collect();
        bw_plugins::classifieds::ClassifiedsRepo::get_listings_for_topics(&state.pool, &tids_i64)
            .await
            .unwrap_or_default()
    } else {
        HashMap::new()
    };
    let hide_avatars = auth.session.as_ref().is_some_and(|s| s.user.hide_avatars);
    let viewer_is_staff_board = auth
        .session
        .as_ref()
        .is_some_and(|s| s.identity.is_staff || s.identity.is_admin);
    let show_viewers = auth.session.is_some()
        || (ctx.settings.allow_guest_access && !ctx.settings.hide_stats_from_guests);
    let board_viewers_vm = if show_viewers {
        PresenceRepo::load_scope_viewers(
            &state.pool,
            Some(board_id),
            None,
            viewer_is_staff_board,
            ctx.settings.guest_display_mode,
            ONLINE_WINDOW_MINUTES,
        )
        .await
        .ok()
        .map(|s| scope_viewers_to_json(&state.urls, &s, &ctx.settings))
    } else {
        None
    };

    let posts_per_page_i64 = i64::from(effective_posts_per_page(&auth, &ctx.settings));
    let mut max_last_post_id = 0i64;
    let mut topic_vms = Vec::with_capacity(topics.len());
    for t in topics {
        if let Some(lpid) = t.last_post_id {
            max_last_post_id = max_last_post_id.max(lpid);
        }
        let is_unread = if let Some(sess) = &auth.session {
            let (t_last_read, unwatched) = topic_read_map
                .get(&TopicId(t.id))
                .copied()
                .map_or((None, false), |(pid, unw)| (Some(pid), unw));
            let eff = effective_read_post_id(sess.user.read_cutoff(), board_cutoff, t_last_read);
            is_topic_unread(t.last_post_id.map(PostId), eff, unwatched)
        } else {
            false
        };
        let (created_iso, created_label) = fmt_time(t.created_at);
        let (last_post_iso, last_post_label) = fmt_time(t.last_post_at);
        let (prefix_name, prefix_color, prefix_url) = t
            .prefix_id
            .and_then(|pid| prefix_map.get(&pid).map(|(n, c)| (pid, n, c)))
            .map_or((None, None, None), |(pid, n, c)| {
                (
                    Some(n.clone()),
                    c.clone(),
                    Some(format!("{board_base_url}?prefix={pid}")),
                )
            });
        let r_sum = rating_map.get(&t.id).copied().unwrap_or_default();
        let topic_url = state.urls.url_for(&resource_path("topics", t.id, &t.slug));
        let total_posts = i64::from(t.reply_count.max(0)) + 1;
        let total_pages = (total_posts + posts_per_page_i64 - 1) / posts_per_page_i64;
        let inline_pages: Vec<InlinePageVm> = topic_inline_pages(total_pages)
            .into_iter()
            .map(|opt| match opt {
                Some(p) => InlinePageVm {
                    num: Some(p),
                    url: Some(if p == 1 {
                        topic_url.clone()
                    } else {
                        format!("{topic_url}?page={p}")
                    }),
                },
                None => InlinePageVm {
                    num: None,
                    url: None,
                },
            })
            .collect();
        let lp_info = t
            .last_post_id
            .and_then(|pid| last_post_map.get(&PostId(pid)));
        let lp_author_name = lp_info
            .map(|lp| lp.author_name_snapshot.clone())
            .unwrap_or_else(|| t.author_name_snapshot.clone());
        let lp_author_url = lp_info
            .and_then(|lp| lp.author_id)
            .map(|uid| state.urls.url_for(&resource_path("users", uid, "")));
        let lp_avatar_url = lp_info.and_then(|lp| {
            resolve_mini_avatar_url(
                &state.urls,
                hide_avatars,
                lp.author_id,
                lp.author_has_uploaded_avatar,
                lp.author_avatar_url.as_deref(),
            )
        });
        let unread_count = if is_unread {
            topic_unread_counts
                .get(&TopicId(t.id))
                .copied()
                .unwrap_or(1)
        } else {
            0
        };
        let classified_vm = classified_map.get(&t.id).map(|l| {
            serde_json::json!({
                "status": l.status,
                "status_label": bw_plugins::classifieds::status_label(&l.status),
                "is_closed": matches!(l.status.as_str(), "sold" | "expired"),
                "price_label": bw_plugins::classifieds::format_price_label(l.price_cents, &l.currency),
                "location": l.location,
                "condition": l.item_condition,
            })
        });
        if let Some(want_status) = active_classified_status {
            let matches_status = classified_map
                .get(&t.id)
                .is_some_and(|l| l.status == want_status);
            if !matches_status {
                continue;
            }
        }
        let unread_count_label = crate::unread_handlers::format_unread_count_label(unread_count);
        topic_vms.push(TopicRowVm {
            id: t.id,
            title: t.title.clone(),
            url: topic_url,
            unread_url: state.urls.url_for(&format!("/topics/{}/unread", t.id)),
            author_name: t.author_name_snapshot,
            is_sticky: t.is_sticky,
            is_locked: t.is_locked,
            is_unread,
            unread_count,
            unread_count_label,
            is_solved: solved_set.contains(&t.id),
            has_poll: t.poll_id.is_some(),
            has_attachments: attach_topic_set.contains(&t.id),
            has_participated: participated_set.contains(&t.id),
            inline_pages,
            prefix_name,
            prefix_color,
            prefix_url,
            reply_count: t.reply_count,
            view_count: t.view_count,
            rating_avg_label: format!("{:.1}", r_sum.avg),
            rating_count: r_sum.count,
            created_iso,
            created_label,
            last_post_iso,
            last_post_label,
            last_post_url: t
                .last_post_id
                .map(|pid| state.urls.url_for(&format!("/posts/{pid}"))),
            last_post_author_name: if t.last_post_id.is_some() {
                Some(lp_author_name.clone())
            } else {
                None
            },
            last_post_author_url: lp_author_url,
            last_post_author_avatar_url: lp_avatar_url,
            last_post_author_initials: author_initials(&lp_author_name),
            last_post_author_hue: author_avatar_hue(&lp_author_name),
            show_avatar: !hide_avatars,
            classified: classified_vm,
        });
    }

    let announcements =
        AnnouncementRepo::list_active_for_scope(&state.pool, Some(board_id)).await?;
    let can_create_topic = eval.can_board(viewer, "topic.create", board_id);
    let can_bulk_lock = eval.can_board(viewer, "mod.lock_any", board_id);
    let can_bulk_sticky = eval.can_board(viewer, "mod.sticky", board_id);
    let can_bulk_move = eval.can_board(viewer, "mod.move", board_id);
    let can_bulk_delete = eval.can_board(viewer, "mod.delete_any", board_id);
    let show_bulk_mod = auth.session.is_some()
        && (can_bulk_lock || can_bulk_sticky || can_bulk_move || can_bulk_delete);
    let jump_boards = load_jump_boards_vm(&state, &allowed_set).await;
    let bulk_mod_vm = serde_json::json!({
        "show": show_bulk_mod,
        "can_lock": can_bulk_lock,
        "can_sticky": can_bulk_sticky,
        "can_move": can_bulk_move,
        "can_delete": can_bulk_delete,
        "action_url": state.urls.url_for(&format!("/mod/boards/{}/bulk-topics", board.id)),
    });
    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, Some(&board));
    let tid = theme.id.clone();

    let board_seo = if state.allow_guest_access.load(Ordering::Relaxed)
        && eval.can_board(None, "board.view", board_id)
    {
        let canon = format!(
            "{}{}",
            state.urls.public_url.trim_end_matches('/'),
            state
                .urls
                .url_for(&resource_path("boards", board.id, &board.slug))
        );
        Some(serde_json::json!({
            "canonical_url": canon,
            "description": board.description.chars().take(180).collect::<String>(),
            "og_type": "website",
            "json_ld": serde_json::Value::Null,
        }))
    } else {
        None
    };

    let html = state.themes.load().render(
        &tid,
        "pages/board_view.html",
        serde_json::json!({
            "site": SiteChrome {
                name: ctx.settings.site_name,
                tagline: "Classic High-Density Bulletin Board".to_string(),
            },
            "theme": theme,
            "page_title": board.name,
            "announcements": announcements,
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
            "viewer_is_staff": auth.session.as_ref().is_some_and(|s| s.identity.is_staff || s.identity.is_admin),
            "viewer_composer_mode": auth.session.as_ref().map_or("visual", |s| s.user.composer_mode.as_str()),
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "board": {
                "id": board.id,
                "name": board.name,
                "description": board.description,
                "max_last_post_id": max_last_post_id,
                "enable_solutions": enable_solutions,
                "enable_topic_ratings": enable_topic_ratings,
                "enable_classifieds": classified_board_cfg.is_some(),
                "feed_url": state.urls.url_for(&format!("/boards/{}/feed", board.id)),
            },
            "active_classified_status": active_classified_status.unwrap_or(""),
            "classified_statuses": bw_plugins::classifieds::CLASSIFIED_STATUSES
                .iter()
                .map(|(k, label)| serde_json::json!({ "key": k, "label": label, "active": active_classified_status == Some(*k) }))
                .collect::<Vec<_>>(),
            "board_base_url": board_base_url,
            "prefixes": prefixes_vm,
            "active_prefix": prefix_id_filter,
            "active_sort": sort,
            "active_filter": filter,
            "show_hidden": show_hidden,
            "is_board_watched": is_board_watched,
            "watch_board_url": state.urls.url_for(&format!("/boards/{}/watch", board.id)),
            "subboards": subboard_vms,
            "topics": topic_vms,
            "bulk_mod": bulk_mod_vm,
            "jump_boards": jump_boards,
            "viewers": board_viewers_vm,
            "pagination": pagination,
            "can_create_topic": can_create_topic,
            "seo": board_seo,
        }),
    )?;

    Ok(Html(html).into_response())
}

pub async fn topic_view_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Path(id_and_slug): Path<String>,
    Query(q): Query<TopicViewQuery>,
) -> Result<Response, WebError> {
    let Some((raw_id, supplied_slug)) = parse_id_and_slug(&id_and_slug) else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    let topic_id = TopicId(raw_id);
    let (topic_opt, ctx) = tokio::try_join!(
        async {
            ForumRepo::get_topic(&state.pool, topic_id)
                .await
                .map_err(WebError::from)
        },
        load_viewer_context(&state, &auth),
    )?;
    let Some(topic) = topic_opt else {
        if let Some(target_tid) = ModRepo::lookup_merged_topic(&state.pool, topic_id).await?
            && let Some(target) = ForumRepo::get_topic(&state.pool, target_tid).await?
            && target.deleted_at.is_none()
            && target.is_approved
            && ctx.evaluator().can_board(
                auth.session.as_ref().map(|s| &s.identity),
                "board.view",
                BoardId(target.board_id),
            )
        {
            let loc = state
                .urls
                .url_for(&resource_path("topics", target.id, &target.slug));
            return Ok((StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, loc)]).into_response());
        }
        return Err(WebError::NotFound("Topic not found".to_string()));
    };

    let eval = ctx.evaluator();
    let viewer = auth.session.as_ref().map(|s| &s.identity);
    let board_id = BoardId(topic.board_id);

    let can_mod_delete = eval.can_board(viewer, "mod.delete_any", board_id);
    let can_mod_approve = eval.can_board(viewer, "mod.approve_posts", board_id);
    let can_see_hidden_topic = can_mod_delete || can_mod_approve;

    // Enforce board.view BEFORE canonical slug redirect!
    if !eval.can_board(viewer, "board.view", board_id)
        || ((!topic.is_approved || topic.deleted_at.is_some()) && !can_see_hidden_topic)
    {
        return Err(WebError::NotFound("Topic not found".to_string()));
    }

    let req_page = parse_page_num(q.page.as_deref());
    if let Some(redir) = redirect_permanent_if_stale_slug(
        &state.urls,
        "topics",
        topic.id,
        supplied_slug,
        &topic.slug,
        Some(req_page),
    ) {
        return Ok(redir);
    }

    let reader_mode = matches!(q.reader.as_deref(), Some("1" | "true" | "yes"));
    let gallery_mode = matches!(q.gallery.as_deref(), Some("1" | "true" | "yes"));
    let author_filter = q
        .author
        .as_deref()
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .filter(|&id| id > 0)
        .map(UserId);
    let search_q =
        q.q.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
    let has_post_filter = reader_mode || author_filter.is_some() || search_q.is_some();

    let total_posts = if has_post_filter {
        ForumRepo::count_topic_posts_filtered(
            &state.pool,
            topic_id,
            reader_mode,
            author_filter,
            search_q.as_deref(),
            &ctx.settings.search_ts_config,
        )
        .await?
    } else if can_see_hidden_topic {
        ModRepo::count_topic_posts_all(&state.pool, topic_id).await?
    } else {
        i64::from(topic.reply_count.max(0)) + 1
    };
    let topic_base_url = state
        .urls
        .url_for(&resource_path("topics", topic.id, &topic.slug));
    let eff_posts_per_page = effective_posts_per_page(&auth, &ctx.settings);
    let pagination = build_pagination_meta(
        topic_base_url.clone(),
        req_page,
        total_posts,
        eff_posts_per_page,
    );
    let offset = (pagination.page - 1) * i64::from(eff_posts_per_page);
    let per_page = i64::from(eff_posts_per_page);
    let (board_opt, posts) =
        tokio::try_join!(ForumRepo::get_board(&state.pool, board_id), async {
            if has_post_filter {
                ForumRepo::list_topic_posts_filtered(
                    &state.pool,
                    topic_id,
                    reader_mode,
                    author_filter,
                    search_q.as_deref(),
                    &ctx.settings.search_ts_config,
                    per_page,
                    offset,
                )
                .await
            } else if can_see_hidden_topic {
                ModRepo::list_topic_posts_for_mod(&state.pool, topic_id, per_page, offset).await
            } else {
                ForumRepo::list_topic_posts_with_authors(&state.pool, topic_id, per_page, offset)
                    .await
            }
        },)?;
    let Some(board) = board_opt else {
        return Err(WebError::NotFound("Board not found".to_string()));
    };

    let post_ids: Vec<PostId> = posts.iter().map(|p| PostId(p.id)).collect();
    let attachments_map = MediaRepo::list_attachments_for_posts(&state.pool, &post_ids).await?;

    let pre_effective_cutoff = if let Some(sess) = &auth.session {
        Some(
            ReadStateRepo::effective_cutoff(&state.pool, sess.user.user_id(), board_id, topic_id)
                .await?,
        )
    } else {
        None
    };

    let page_max_post_id = posts.iter().map(|p| p.id).max().map(PostId);
    if let (Some(sess), Some(eff)) = (&auth.session, pre_effective_cutoff)
        && should_advance_topic_read(page_max_post_id, eff)
        && let Some(pmax) = page_max_post_id
    {
        ReadStateRepo::advance_topic_read(&state.pool, sess.user.user_id(), topic_id, pmax).await?;
    }

    state.record_topic_view(topic_id);

    let reply_ban = if let Some(sess) = &auth.session {
        ForumRepo::get_topic_reply_ban(&state.pool, topic_id, sess.user.user_id()).await?
    } else {
        None
    };
    let reply_ban_expires = reply_ban.as_ref().map(|b| b.expires_at);
    let can_reply = eval.can_reply_to_topic(
        viewer,
        board_id,
        topic.is_locked,
        reply_ban_expires,
        Utc::now(),
    );

    fn decode_basic_entities(raw: &str) -> String {
        raw.replace("&quot;", "\"")
            .replace("&#x27;", "'")
            .replace("&#39;", "'")
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
    }

    fn collapse_ignored_quotes(
        html: &str,
        ignored_map: &HashMap<UserId, (String, String, bool)>,
    ) -> String {
        if ignored_map.values().all(|(_, _, c)| !c) || !html.contains("data-quote-author=") {
            return html.to_string();
        }
        let mut out = String::with_capacity(html.len());
        let mut cursor = 0usize;
        while let Some(rel_start) = html[cursor..].find("<blockquote") {
            let start = cursor + rel_start;
            out.push_str(&html[cursor..start]);
            let Some(rel_gt) = html[start..].find('>') else {
                out.push_str(&html[start..]);
                return out;
            };
            let open_end = start + rel_gt + 1;
            let open_tag = &html[start..open_end];
            let matched_author = open_tag
                .split_once("data-quote-author=\"")
                .and_then(|(_, rest)| rest.split_once('"'))
                .map(|(val, _)| decode_basic_entities(val))
                .is_some_and(|author| {
                    ignored_map.values().any(|(uname, dname, collapse)| {
                        *collapse
                            && (uname.eq_ignore_ascii_case(&author)
                                || dname.eq_ignore_ascii_case(&author))
                    })
                });

            if !matched_author {
                out.push_str(open_tag);
                cursor = open_end;
                continue;
            }

            // Find matching closing </blockquote>
            let mut depth = 1usize;
            let mut scan = open_end;
            let mut close_end = None;
            while depth > 0 {
                let next_open = html[scan..].find("<blockquote");
                let next_close = html[scan..].find("</blockquote>");
                match (next_open, next_close) {
                    (Some(o), Some(c)) if o < c => {
                        depth += 1;
                        scan += o + "<blockquote".len();
                    }
                    (_, Some(c)) => {
                        depth -= 1;
                        scan += c + "</blockquote>".len();
                        if depth == 0 {
                            close_end = Some(scan);
                        }
                    }
                    _ => break,
                }
            }

            if let Some(end) = close_end {
                out.push_str("<details class=\"bw-ignored-quote\"><summary>Quote from ignored user (click to expand)</summary>");
                out.push_str(&html[start..end]);
                out.push_str("</details>");
                cursor = end;
            } else {
                out.push_str(&html[start..]);
                return out;
            }
        }
        out.push_str(&html[cursor..]);
        out
    }

    let now = Utc::now();
    let (ignored_map, topic_watch_mode, topic_prefix_name) = tokio::try_join!(
        async {
            if let Some(ref sess) = auth.session {
                IgnoreRepo::get_ignored_map(&state.pool, sess.user.user_id()).await
            } else {
                Ok(HashMap::new())
            }
        },
        async {
            if let Some(ref sess) = auth.session {
                WatchRepo::get_topic_watch_mode(&state.pool, sess.user.user_id(), topic_id).await
            } else {
                Ok(TopicWatchMode::Normal)
            }
        },
        async {
            if let Some(pid) = topic.prefix_id {
                sqlx::query_scalar::<_, String>("SELECT name FROM topic_prefixes WHERE id = $1")
                    .bind(pid)
                    .fetch_optional(&state.pool)
                    .await
                    .map_err(bw_db::error::DbError::from)
            } else {
                Ok(None)
            }
        },
    )?;
    let watch_mode_str = match topic_watch_mode {
        TopicWatchMode::Normal => "normal",
        TopicWatchMode::Notify => "notify",
        TopicWatchMode::Unwatch => "unwatch",
        TopicWatchMode::Hide => "hide",
    };

    let (can_bookmark, bookmarked_set) = if let Some(ref sess) = auth.session
        && state.is_plugin_enabled("bookmarks").await
        && crate::plugin_handlers::can_use_bookmarks(&ctx, &sess.identity)
    {
        let set = bw_plugins::bookmarks::BookmarksRepo::bookmarked_post_ids(
            &state.pool,
            sess.user.user_id(),
            &post_ids,
        )
        .await?;
        (true, set)
    } else {
        (false, HashSet::new())
    };

    let (
        threadmarks,
        backlinks,
        enable_solutions,
        solution_post_id,
        slow_mode_seconds,
        gallery_items,
        reply_draft,
    ) = tokio::try_join!(
        ThreadmarkRepo::list_for_topic(&state.pool, topic_id),
        BacklinkRepo::list_for_topic_rbac(&state.pool, topic_id, &ctx.allowed_boards),
        SolutionRepo::board_solutions_enabled(&state.pool, board_id),
        SolutionRepo::get_topic_solution_post_id(&state.pool, topic_id),
        SlowModeRepo::get_topic_slow_mode(&state.pool, topic_id),
        async {
            if gallery_mode {
                ThreadmarkRepo::list_topic_gallery(&state.pool, topic_id).await
            } else {
                Ok(Vec::new())
            }
        },
        async {
            if let Some(ref sess) = auth.session {
                MediaRepo::get_draft(&state.pool, sess.user.user_id(), None, Some(topic_id)).await
            } else {
                Ok(None)
            }
        },
    )?;

    let topic_id_slice = [topic.id];
    let (enable_topic_ratings, topic_rating_map, user_topic_rating) = tokio::try_join!(
        bw_db::v15::TopicRatingRepo::is_enabled_for_board(&state.pool, board_id),
        bw_db::v15::TopicRatingRepo::load_topic_summaries(&state.pool, &topic_id_slice),
        async {
            if let Some(ref sess) = auth.session {
                bw_db::v15::TopicRatingRepo::get_user_rating(
                    &state.pool,
                    topic_id,
                    sess.user.user_id(),
                )
                .await
            } else {
                Ok(None)
            }
        },
    )?;
    let topic_rating = topic_rating_map.get(&topic.id).copied().unwrap_or_default();
    let gif_picker_enabled = crate::v15_handlers::gif_picker_enabled(&state).await;

    let enable_solutions = ctx.settings.feature_solutions && enable_solutions;
    let enable_topic_ratings = ctx.settings.feature_topic_ratings && enable_topic_ratings;
    let threadmarks = if ctx.settings.feature_threadmarks {
        threadmarks
    } else {
        Vec::new()
    };
    let backlinks = if ctx.settings.feature_backlinks {
        backlinks
    } else {
        Vec::new()
    };
    let is_topic_op = auth
        .session
        .as_ref()
        .is_some_and(|s| topic.author_id == Some(s.user.id));
    let is_board_mod = auth
        .session
        .as_ref()
        .is_some_and(|s| eval.can_moderate_board(&s.identity, board_id));
    let can_manage_threadmarks = ctx.settings.feature_threadmarks && (is_topic_op || is_board_mod);
    let can_mark_solution = enable_solutions && (is_topic_op || is_board_mod);

    let threadmark_map: HashMap<i64, (String, String)> = threadmarks
        .iter()
        .map(|tm| (tm.post_id, (tm.label.clone(), tm.category.clone())))
        .collect();
    let threadmarks_vm: Vec<serde_json::Value> = threadmarks
        .iter()
        .map(|tm| {
            serde_json::json!({
                "post_id": tm.post_id,
                "label": tm.label,
                "category": tm.category,
                "url": state.urls.url_for(&format!("/posts/{}", tm.post_id)),
            })
        })
        .collect();
    let backlinks_vm: Vec<serde_json::Value> = backlinks
        .into_iter()
        .map(|bl| {
            serde_json::json!({
                "source_post_id": bl.source_post_id,
                "source_topic_title": bl.source_topic_title,
                "source_board_name": bl.source_board_name,
                "author_name": bl.author_name,
                "url": state.urls.url_for(&format!("/posts/{}", bl.source_post_id)),
            })
        })
        .collect();
    let gallery_vm: Vec<serde_json::Value> = gallery_items
        .into_iter()
        .map(|g| {
            let is_image = g.mime_type.starts_with("image/") && g.mime_type != "image/svg+xml";
            serde_json::json!({
                "attachment_id": g.attachment_id,
                "post_id": g.post_id,
                "filename": g.filename,
                "mime_type": g.mime_type,
                "is_image": is_image,
                "size_label": human_size(g.size_bytes),
                "author_name": g.author_name,
                "url": state.urls.url_for(&format!("/attachments/{}/{}", g.attachment_id, slugify(&g.filename))),
                "post_url": state.urls.url_for(&format!("/posts/{}", g.post_id)),
            })
        })
        .collect();
    let solution_banner = if let Some(spid) = solution_post_id {
        if let Some(sp) = ForumRepo::get_post(&state.pool, PostId(spid)).await? {
            let excerpt: String = sp
                .body_raw
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(260)
                .collect();
            Some(serde_json::json!({
                "post_id": sp.id,
                "author_name": sp.author_name_snapshot,
                "excerpt": excerpt,
                "url": state.urls.url_for(&format!("/posts/{}", sp.id)),
            }))
        } else {
            None
        }
    } else {
        None
    };

    let reactions_enabled = state.is_plugin_enabled("reactions").await;
    let reactions_map = if reactions_enabled {
        ReactionsRepo::summaries_for_posts(
            &state.pool,
            &post_ids,
            auth.session.as_ref().map(|s| s.user.user_id()),
        )
        .await?
    } else {
        HashMap::new()
    };

    let topic_tags = if ctx.settings.feature_tags {
        TagRepo::list_for_topic(&state.pool, topic_id).await?
    } else {
        Vec::new()
    };
    let topic_tags_csv = topic_tags
        .iter()
        .map(|t| t.slug.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let topic_tags_vm: Vec<serde_json::Value> = topic_tags
        .into_iter()
        .map(|t| {
            serde_json::json!({
                "slug": t.slug,
                "name": t.name,
                "url": state.urls.url_for(&format!("/tags/{}", t.slug)),
            })
        })
        .collect();

    let viewer_is_staff_topic = auth
        .session
        .as_ref()
        .is_some_and(|s| s.identity.is_staff || s.identity.is_admin);
    let topic_staff_notes_vm: Vec<serde_json::Value> = if viewer_is_staff_topic {
        StaffNoteRepo::list_for_target(&state.pool, "topic", topic.id)
            .await?
            .into_iter()
            .map(|n| {
                serde_json::json!({
                    "id": n.id,
                    "author_name": n.author_name_snapshot,
                    "body": n.body,
                    "created_label": fmt_time(n.created_at).1,
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    let author_ids: Vec<i64> = posts.iter().filter_map(|p| p.author_id).collect();
    let online_authors = PresenceRepo::online_user_ids(
        &state.pool,
        &author_ids,
        viewer_is_staff_topic,
        auth.session.as_ref().map(|s| s.user.user_id()),
        ONLINE_WINDOW_MINUTES,
    )
    .await
    .unwrap_or_default();

    let mut rendered_bodies: Vec<String> = posts
        .iter()
        .map(|p| {
            if ignored_map.is_empty() {
                p.body_html_cache.clone()
            } else {
                collapse_ignored_quotes(&p.body_html_cache, &ignored_map)
            }
        })
        .collect();
    crate::v156_handlers::apply_mirrored_images_to_bodies(
        &state,
        ctx.settings.mirror_external_images,
        &mut rendered_bodies,
    )
    .await;

    let mut first_new_post_id: Option<i64> = None;
    let mut new_posts_on_page: usize = 0;
    let mut has_older_read_above = false;
    for p in &posts {
        let is_new_p = pre_effective_cutoff.is_some_and(|cut| p.id > cut.0);
        if is_new_p {
            new_posts_on_page += 1;
            if first_new_post_id.is_none() {
                first_new_post_id = Some(p.id);
            }
        } else if first_new_post_id.is_none() {
            has_older_read_above = true;
        }
    }
    let show_new_posts_divider = first_new_post_id.is_some()
        && (has_older_read_above
            || (pagination.page > 1
                && pre_effective_cutoff.is_some_and(|cut| {
                    cut.0 > 0 && topic.first_post_id.is_some_and(|fp| cut.0 >= fp)
                })));
    let topic_has_unread_after_page = pre_effective_cutoff.is_some_and(|cut| {
        !has_post_filter
            && pagination.page < pagination.total_pages
            && topic
                .last_post_id
                .is_some_and(|lpid| lpid > cut.0 && page_max_post_id.is_none_or(|pm| lpid > pm.0))
    });
    let jump_unread_later_url = if topic_has_unread_after_page && new_posts_on_page == 0 {
        Some(state.urls.url_for(&format!("/topics/{}/unread", topic.id)))
    } else {
        None
    };
    let (more_unread_next_page, more_unread_next_page_url) = if topic_has_unread_after_page {
        let next_p = pagination.page + 1;
        (
            Some(next_p),
            Some(format!("{topic_base_url}?page={next_p}")),
        )
    } else {
        (None, None)
    };

    let mut post_vms = Vec::with_capacity(posts.len());
    for (idx, p) in posts.into_iter().enumerate() {
        let ordinal = offset + i64::try_from(idx).unwrap_or(0) + 1;
        let (created_iso, created_label) = fmt_time(p.created_at);
        let edited_label = p.edited_at.map(|ts| fmt_time(ts).1);
        let is_new = pre_effective_cutoff.is_some_and(|cut| p.id > cut.0);
        let can_edit = eval.can_edit_post(
            viewer,
            board_id,
            p.author_id.map(UserId),
            topic.is_locked,
            p.created_at,
            None,
            now,
        );
        let can_view_rev = eval.can_board(viewer, "post.view_revisions", board_id)
            || eval.can_board(viewer, "mod.edit_any", board_id);
        let can_view_inline = eval.can_board(viewer, "attachment.view_inline", board_id);
        let atts = attachments_map
            .get(&PostId(p.id))
            .map(|list| {
                list.iter()
                    .map(|a| {
                        serde_json::json!({
                            "id": a.id,
                            "filename": a.filename,
                            "mime_type": a.mime_type,
                            "size_label": human_size(a.size_bytes),
                            "url": state.urls.url_for(&format!("/attachments/{}/{}", a.id, slugify(&a.filename))),
                            "poster_url": a.thumbnail_key.as_ref().map(|_| state.urls.url_for(&format!("/attachments/{}?thumb=1", a.id))),
                            "is_image": crate::composer_handlers::is_safe_raster_mime(&a.mime_type),
                            "is_audio": crate::composer_handlers::is_safe_audio_mime(&a.mime_type),
                            "is_video": crate::composer_handlers::is_safe_video_mime(&a.mime_type),
                            "can_view_inline": can_view_inline,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        let badge_variant = if p.author_is_admin {
            "admin"
        } else if p.author_is_staff {
            "mod"
        } else {
            "member"
        };

        let is_ignored_author = p
            .author_id
            .is_some_and(|uid| ignored_map.contains_key(&UserId(uid)));
        let body_html = rendered_bodies
            .get(idx)
            .cloned()
            .unwrap_or_else(|| p.body_html_cache.clone());

        let can_delete_post = can_mod_delete
            || (p.author_id == auth.session.as_ref().map(|s| s.user.id)
                && eval.can_board(viewer, "post.delete_own", board_id));
        let can_report_post =
            auth.session.is_some() && eval.can_board(viewer, "post.report", board_id);
        let is_deleted = p.deleted_at.is_some();
        let is_unapproved = !p.is_approved;

        let hide_avatars_topic = auth.session.as_ref().is_some_and(|s| s.user.hide_avatars);
        let is_op = p.author_id.is_some() && p.author_id == topic.author_id;
        let post_rel_path = format!("/posts/{}", p.id);
        let canonical_permalink_url = canonical_url_for(&state.urls, &post_rel_path);
        let (share_title, share_ref_md, share_ref_bbcode) =
            format_post_share_refs(&topic.title, ordinal, &canonical_permalink_url);
        post_vms.push(serde_json::json!({
            "id": p.id,
            "ordinal": ordinal,
            "is_op": is_op,
            "is_ignored_author": is_ignored_author,
            "is_deleted": is_deleted,
            "is_unapproved": is_unapproved,
            "can_delete": can_delete_post,
            "can_approve": can_mod_approve && is_unapproved,
            "can_report": can_report_post,
            "can_bookmark": can_bookmark,
            "bookmarked": bookmarked_set.contains(&PostId(p.id)),
            "reactions": reactions_map.get(&PostId(p.id)).cloned().unwrap_or_default(),
            "is_solution": solution_post_id == Some(p.id),
            "can_mark_solution": can_mark_solution,
            "threadmark_label": threadmark_map.get(&p.id).map(|(l, _)| l.as_str()),
            "threadmark_category": threadmark_map.get(&p.id).map(|(_, c)| c.as_str()),
            "can_threadmark": can_manage_threadmarks,
            "author_id": p.author_id,
            "author_is_online": p.author_id.is_some_and(|uid| online_authors.contains(&uid)),
            "author_name": p.author_name_snapshot,
            "author_url": p.author_id.map(|uid| state.urls.url_for(&resource_path("users", uid, ""))),
            "author_group": p.author_group_name,
            "author_badge_variant": badge_variant,
            "author_custom_title": p.author_custom_title,
            "author_post_count": p.author_post_count,
            "author_avatar_url": if p.author_has_avatar && !hide_avatars_topic {
                p.author_id.map(|uid| state.urls.url_for(&format!("/avatars/{uid}")))
            } else {
                None
            },
            "author_joined_label": p.author_joined_at.map(|ts| ts.format("%b %Y").to_string()),
            "author_signature_html": if auth.session.as_ref().is_some_and(|s| s.user.hide_signatures) {
                ""
            } else {
                &p.author_signature_html
            },
            "permalink_url": state.urls.url_for(&post_rel_path),
            "canonical_permalink_url": canonical_permalink_url,
            "share_title": share_title,
            "share_ref_md": share_ref_md,
            "share_ref_bbcode": share_ref_bbcode,
            "created_iso": created_iso,
            "created_label": created_label,
            "is_new": is_new,
            "body_format": p.body_format,
            "body_html": body_html,
            "attachments": atts,
            "edited_label": edited_label,
            "edit_reason": p.edit_reason,
            "can_edit": can_edit,
            "edit_url": state.urls.url_for(&format!("/posts/{}/edit", p.id)),
            "revisions_url": if can_view_rev && p.edited_at.is_some() {
                Some(state.urls.url_for(&format!("/posts/{}/revisions", p.id)))
            } else {
                None
            },
        }));
    }

    let poll_vm = if let Some(pid) = topic.poll_id {
        if let Some(pv) = PollRepo::get_poll_view(
            &state.pool,
            pid,
            auth.session.as_ref().map(|s| s.user.user_id()),
        )
        .await?
        {
            let expired = pv.poll.expires_at.is_some_and(|e| e <= Utc::now());
            let has_voted = !pv.viewer_choice_ids.is_empty();
            let show_results = match pv.poll.hide_results_mode.as_str() {
                "after_vote" => has_voted || expired,
                "after_expiry" => expired,
                _ => true,
            };
            let can_vote = auth.session.is_some()
                && eval.can_board(viewer, "poll.vote", board_id)
                && !pv.poll.is_locked
                && !expired
                && (!has_voted || pv.poll.change_vote);
            let total_votes = pv.total_votes.max(1);
            let choices_vm: Vec<serde_json::Value> = pv
                .choices
                .iter()
                .map(|c| {
                    let pct = (i64::from(c.vote_count) * 100) / total_votes;
                    serde_json::json!({
                        "id": c.id,
                        "label": c.label,
                        "vote_count": c.vote_count,
                        "pct": pct,
                        "voted": pv.viewer_choice_ids.contains(&c.id),
                    })
                })
                .collect();
            Some(serde_json::json!({
                "id": pv.poll.id,
                "question": pv.poll.question,
                "max_votes": pv.poll.max_votes,
                "multiple": pv.poll.max_votes > 1,
                "change_vote": pv.poll.change_vote,
                "is_locked": pv.poll.is_locked,
                "expired": expired,
                "has_voted": has_voted,
                "show_results": show_results,
                "can_vote": can_vote,
                "total_voters": pv.total_voters,
                "vote_url": state.urls.url_for(&format!("/polls/{}/vote", pv.poll.id)),
                "choices": choices_vm,
            }))
        } else {
            None
        }
    } else {
        None
    };

    let can_mod_lock = eval.can_board(viewer, "mod.lock_any", board_id)
        || (topic.author_id == auth.session.as_ref().map(|s| s.user.id)
            && eval.can_board(viewer, "topic.lock_own", board_id));
    let can_mod_sticky = eval.can_board(viewer, "mod.sticky", board_id);
    let can_mod_move = eval.can_board(viewer, "mod.move", board_id);
    let can_mod_split_merge = eval.can_board(viewer, "mod.split_merge", board_id);
    let can_mod_reply_ban = eval.can_board(viewer, "mod.reply_ban", board_id);
    let show_mod_tools = can_mod_lock
        || can_mod_sticky
        || can_mod_move
        || can_mod_split_merge
        || can_mod_delete
        || can_mod_reply_ban;

    let (move_boards_vm, reply_bans_vm) = if show_mod_tools {
        let (_, all_b) = ForumRepo::list_categories_and_boards(&state.pool).await?;
        let boards_json: Vec<serde_json::Value> = all_b
            .into_iter()
            .filter(|b| eval.can_board(viewer, "board.view", BoardId(b.id)))
            .map(|b| serde_json::json!({ "id": b.id, "name": b.name }))
            .collect();
        let bans_json = if can_mod_reply_ban {
            ModRepo::list_topic_reply_bans(&state.pool, topic_id)
                .await?
                .into_iter()
                .map(|rb| {
                    serde_json::json!({
                        "user_id": rb.user_id,
                        "username": rb.username,
                        "reason": rb.reason,
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
        (boards_json, bans_json)
    } else {
        (Vec::new(), Vec::new())
    };

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, Some(&board));
    let tid = theme.id.clone();

    let (is_federated, remote_origin_url): (bool, String) =
        sqlx::query_as("SELECT is_federated, remote_origin_url FROM topics WHERE id = $1")
            .bind(topic.id)
            .fetch_optional(&state.pool)
            .await
            .ok()
            .flatten()
            .unwrap_or((false, String::new()));

    let is_members_only_link = !state.allow_guest_access.load(Ordering::Relaxed)
        || !eval.can_board(None, "board.view", board_id);
    let topic_vm = serde_json::json!({
        "id": topic.id,
        "board_id": topic.board_id,
        "title": topic.title,
        "base_url": topic_base_url,
        "is_members_only_link": is_members_only_link,
        "author_id": topic.author_id,
        "prefix_name": topic_prefix_name,
        "author_name": topic.author_name_snapshot,
        "is_sticky": topic.is_sticky,
        "is_locked": topic.is_locked,
        "is_federated": is_federated,
        "remote_origin_url": remote_origin_url,
        "is_deleted": topic.deleted_at.is_some(),
        "is_approved": topic.is_approved,
        "view_count": topic.view_count,
        "slow_mode_seconds": slow_mode_seconds,
        "enable_solutions": enable_solutions,
        "solution_post_id": solution_post_id,
        "enable_topic_ratings": enable_topic_ratings,
        "rating_avg_label": format!("{:.1}", topic_rating.avg),
        "rating_count": topic_rating.count,
        "user_rating": user_topic_rating.unwrap_or(0),
    });
    let mod_tools_vm = serde_json::json!({
        "show": show_mod_tools,
        "can_lock": can_mod_lock,
        "can_sticky": can_mod_sticky,
        "can_move": can_mod_move,
        "can_split_merge": can_mod_split_merge,
        "can_delete": can_mod_delete,
        "can_reply_ban": can_mod_reply_ban,
        "move_boards": move_boards_vm,
        "reply_bans": reply_bans_vm,
    });

    let can_upload_attachment =
        auth.session.is_some() && eval.can_board(viewer, "attachment.upload", board_id);
    let toolbar_smileys = AdminRepo::list_smileys(&state.pool)
        .await
        .map(|list| load_toolbar_smileys_json(&state.urls, &list))
        .unwrap_or_default();
    let show_topic_viewers = auth.session.is_some()
        || (ctx.settings.allow_guest_access && !ctx.settings.hide_stats_from_guests);
    let topic_viewers_vm = if show_topic_viewers {
        PresenceRepo::load_scope_viewers(
            &state.pool,
            None,
            Some(topic_id),
            viewer_is_staff_topic,
            ctx.settings.guest_display_mode,
            ONLINE_WINDOW_MINUTES,
        )
        .await
        .ok()
        .map(|s| scope_viewers_to_json(&state.urls, &s, &ctx.settings))
    } else {
        None
    };

    let allowed_set_topic: HashSet<BoardId> = ctx.allowed_boards.iter().copied().collect();
    let jump_boards_topic = load_jump_boards_vm(&state, &allowed_set_topic).await;
    let reply_ban_vm = reply_ban.map(|b| serde_json::json!({ "reason": b.reason }));
    let default_post_format_str = match ctx.settings.default_post_format {
        bw_core::types::BodyFormat::Markdown => "markdown",
        bw_core::types::BodyFormat::SmfBbcode => "smf_bbcode",
    };

    let topic_seo = if state.allow_guest_access.load(Ordering::Relaxed)
        && eval.can_board(None, "board.view", board_id)
        && topic.is_approved
        && topic.deleted_at.is_none()
    {
        let canon = format!(
            "{}{}",
            state.urls.public_url.trim_end_matches('/'),
            state
                .urls
                .url_for(&resource_path("topics", topic.id, &topic.slug))
        );
        let first_snippet = topic.title.chars().take(180).collect::<String>();
        let ld = serde_json::json!({
            "@context": "https://schema.org",
            "@type": "DiscussionForumPosting",
            "headline": topic.title,
            "url": canon,
            "datePublished": topic.created_at.to_rfc3339(),
            "author": {
                "@type": "Person",
                "name": topic.author_name_snapshot,
            },
            "interactionStatistic": {
                "@type": "InteractionCounter",
                "interactionType": "https://schema.org/CommentAction",
                "userInteractionCount": topic.reply_count,
            },
            "text": first_snippet,
        });
        let ld_str = serde_json::to_string(&ld)
            .unwrap_or_default()
            .replace("</", "<\\/");
        Some(serde_json::json!({
            "canonical_url": canon,
            "description": first_snippet,
            "og_type": "article",
            "json_ld": ld_str,
        }))
    } else {
        None
    };

    let sponsor_between_posts_html =
        crate::plugin_ecosystem_handlers::render_visible_sponsor_slot_html(
            &state,
            &auth,
            "between_posts",
        )
        .await;

    let classified_listing_vm = if state.is_plugin_enabled("classifieds").await {
        bw_plugins::classifieds::ClassifiedsRepo::get_listing(&state.pool, topic_id)
            .await
            .ok()
            .flatten()
            .map(|l| {
                let can_manage = auth.session.as_ref().is_some_and(|s| {
                    topic.author_id == Some(s.user.id)
                        || s.identity.is_admin
                        || s.identity.is_staff
                        || eval.can_board(Some(&s.identity), "mod.lock", board_id)
                });
                serde_json::json!({
                    "status": l.status,
                    "status_label": bw_plugins::classifieds::status_label(&l.status),
                    "is_closed": matches!(l.status.as_str(), "sold" | "expired"),
                    "price_label": bw_plugins::classifieds::format_price_label(l.price_cents, &l.currency),
                    "location": l.location,
                    "condition": l.item_condition,
                    "expires_label": l.expires_at.map(|ts| fmt_time(ts).1),
                    "can_manage": can_manage,
                    "status_action_url": state.urls.url_for(&format!("/plugins/classifieds/topics/{}/status", topic.id)),
                    "statuses": bw_plugins::classifieds::CLASSIFIED_STATUSES
                        .iter()
                        .map(|(k, label)| serde_json::json!({ "key": k, "label": label, "current": l.status == *k }))
                        .collect::<Vec<_>>(),
                })
            })
    } else {
        None
    };

    let html = state.themes.load().render(
        &tid,
        "pages/topic_view.html",
        serde_json::json!({
            "sponsor_between_posts_html": sponsor_between_posts_html,
            "classified_listing": classified_listing_vm,
            "site": SiteChrome {
                name: ctx.settings.site_name,
                tagline: "Classic High-Density Bulletin Board".to_string(),
            },
            "theme": theme,
            "page_title": topic.title,
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
            "viewer_is_staff": auth.session.as_ref().is_some_and(|s| s.identity.is_staff || s.identity.is_admin),
            "viewer_composer_mode": auth.session.as_ref().map_or("visual", |s| s.user.composer_mode.as_str()),
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "board_name": board.name,
            "board_url": state.urls.url_for(&resource_path("boards", board.id, &board.slug)),
            "watch_url": state.urls.url_for(&format!("/topics/{}/watch", topic.id)),
            "watch_mode": watch_mode_str,
            "topic": topic_vm,
            "gif_picker_enabled": gif_picker_enabled,
            "can_upload_attachment": can_upload_attachment,
            "toolbar_smileys": toolbar_smileys,
            "viewers": topic_viewers_vm,
            "jump_boards": jump_boards_topic,
            "threadmarks": threadmarks_vm,
            "topic_tags": topic_tags_vm,
            "topic_tags_csv": topic_tags_csv,
            "backlinks": backlinks_vm,
            "gallery_items": gallery_vm,
            "solution_banner": solution_banner,
            "reader_mode": reader_mode,
            "gallery_mode": gallery_mode,
            "author_filter": author_filter.map(|u| u.0),
            "topic_search_q": search_q.unwrap_or_default(),
            "can_manage_threadmarks": can_manage_threadmarks,
            "can_mark_solution": can_mark_solution,
            "reactions_enabled": reactions_enabled,
            "staff_notes": topic_staff_notes_vm,
            "quick_reply_draft": reply_draft.map(|d| d.body_raw).unwrap_or_default(),
            "mod_tools": mod_tools_vm,
            "poll": poll_vm,
            "posts": post_vms,
            "first_new_post_id": first_new_post_id,
            "new_posts_on_page": new_posts_on_page,
            "show_new_posts_divider": show_new_posts_divider,
            "jump_unread_later_url": jump_unread_later_url,
            "more_unread_next_page": more_unread_next_page,
            "more_unread_next_page_url": more_unread_next_page_url,
            "page_max_post_id": page_max_post_id.map_or(0, |p| p.0),
            "eff_posts_per_page": eff_posts_per_page,
            "has_post_filter": has_post_filter,
            "pagination": pagination,
            "can_reply": can_reply,
            "reply_ban": reply_ban_vm,
            "allow_format_choice": ctx.settings.allow_format_choice,
            "default_post_format": default_post_format_str,
            "seo": topic_seo,
        }),
    )?;

    Ok(Html(html).into_response())
}

pub async fn post_permalink_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(post_id): Path<i64>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let viewer = auth.session.as_ref().map(|s| &s.identity);

    let eff_ppp = effective_posts_per_page(&auth, &ctx.settings);
    let Some((topic_id, topic_slug, board_id, page)) =
        ForumRepo::post_page_location(&state.pool, PostId(post_id), eff_ppp).await?
    else {
        return Err(WebError::NotFound("Post not found".to_string()));
    };

    if !eval.can_board(viewer, "board.view", board_id) {
        return Err(WebError::NotFound("Post not found".to_string()));
    }

    let mut target = state
        .urls
        .url_for(&resource_path("topics", topic_id.0, &topic_slug));
    if page > 1 {
        target.push_str(&format!("?page={page}"));
    }
    target.push_str(&format!("#post-{post_id}"));
    Ok((StatusCode::FOUND, [(header::LOCATION, target)]).into_response())
}

pub async fn recent_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<PageQuery>,
) -> Result<Html<String>, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let req_page = parse_page_num(q.page.as_deref());
    let per_page = ctx.settings.posts_per_page;
    let offset = (req_page - 1) * i64::from(per_page);
    let rows = if let Some(ref sess) = auth.session {
        let ignored_map = IgnoreRepo::get_ignored_map(&state.pool, sess.user.user_id()).await?;
        if ignored_map.is_empty() {
            ForumRepo::list_recent_posts(
                &state.pool,
                &ctx.allowed_boards,
                i64::from(per_page),
                offset,
            )
            .await?
        } else {
            let ignored_ids: Vec<i64> = ignored_map.keys().map(|u| u.0).collect();
            ForumRepo::list_recent_posts_filtered(
                &state.pool,
                &ctx.allowed_boards,
                &ignored_ids,
                i64::from(per_page),
                offset,
            )
            .await?
        }
    } else {
        ForumRepo::list_recent_posts(
            &state.pool,
            &ctx.allowed_boards,
            i64::from(per_page),
            offset,
        )
        .await?
    };

    let posts_vm: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|r| {
            let (created_iso, created_label) = fmt_time(r.created_at);
            serde_json::json!({
                "post_id": r.post_id,
                "board_name": r.board_name,
                "board_url": state.urls.url_for(&resource_path("boards", r.board_id, &r.board_slug)),
                "topic_title": r.topic_title,
                "post_url": state.urls.url_for(&format!("/posts/{}", r.post_id)),
                "author_name": r.author_name_snapshot,
                "body_html": r.body_html_cache,
                "created_iso": created_iso,
                "created_label": created_label,
            })
        })
        .collect();

    let pagination = build_pagination_meta(
        state.urls.url_for("/recent"),
        req_page,
        offset + i64::try_from(posts_vm.len()).unwrap_or(0),
        per_page,
    );
    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();

    let html = state.themes.load().render(
        &tid,
        "pages/recent.html",
        serde_json::json!({
            "site": SiteChrome {
                name: ctx.settings.site_name,
                tagline: "Recent Posts".to_string(),
            },
            "theme": theme,
            "page_title": "Recent Posts",
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
            "unread_badge": ctx.unread_badge,
            "posts": posts_vm,
            "pagination": pagination,
        }),
    )?;
    Ok(Html(html))
}

pub async fn search_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<SearchQuery>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let viewer = auth.session.as_ref().map(|s| &s.identity);

    if !eval.can_global(viewer, "search.use") {
        return Err(WebError::Forbidden(
            "Search permission is disabled for your account.".to_string(),
        ));
    }

    let raw_query = q.q.as_deref().map(str::trim).unwrap_or("");
    let mut parsed_query = parse_search_query(raw_query);
    let board_filter = q
        .board
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    if parsed_query.board_slug.is_none() {
        parsed_query.board_slug.clone_from(&board_filter);
    }
    let author_filter = q
        .author
        .as_deref()
        .map(|s| s.trim().trim_start_matches('@'))
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    if parsed_query.author.is_none() {
        parsed_query.author.clone_from(&author_filter);
    }
    let after_str = q.after.as_deref().map(str::trim).unwrap_or("");
    if parsed_query.after.is_none()
        && let Ok(d) = chrono::NaiveDate::parse_from_str(after_str, "%Y-%m-%d")
        && let Some(dt) = d.and_hms_opt(0, 0, 0)
    {
        parsed_query.after = Some(chrono::TimeZone::from_utc_datetime(&Utc, &dt));
    }
    let before_str = q.before.as_deref().map(str::trim).unwrap_or("");
    if parsed_query.before.is_none()
        && let Ok(d) = chrono::NaiveDate::parse_from_str(before_str, "%Y-%m-%d")
        && let Some(dt) = d.and_hms_opt(23, 59, 59)
    {
        parsed_query.before = Some(chrono::TimeZone::from_utc_datetime(&Utc, &dt));
    }
    let title_only_checked = matches!(q.title_only.as_deref(), Some("1" | "true" | "on"));
    if title_only_checked {
        parsed_query.in_title_only = true;
    }
    let sort_str = match q.sort.as_deref() {
        Some("newest") => {
            parsed_query.sort = SearchSort::Newest;
            "newest"
        }
        Some("oldest") => {
            parsed_query.sort = SearchSort::Oldest;
            "oldest"
        }
        _ => {
            parsed_query.sort = SearchSort::Relevance;
            "relevance"
        }
    };
    let min_rating_param = q
        .min_rating
        .as_deref()
        .and_then(|s| s.trim().parse::<u8>().ok())
        .filter(|n| (1..=5).contains(n));
    if parsed_query.min_rating.is_none() {
        parsed_query.min_rating = min_rating_param;
    }
    let has_search_criteria = parsed_query.has_any_criteria();
    let allowed_search_set: HashSet<BoardId> = ctx.allowed_boards.iter().copied().collect();
    let search_boards = load_jump_boards_vm(&state, &allowed_search_set).await;
    let page = parse_page_num(q.page.as_deref());
    let limit = 25i64;
    let offset = (page - 1) * limit;

    let hits = if !has_search_criteria {
        Vec::new()
    } else {
        execute_structured_search(
            &state.pool,
            &state.config.search,
            &ctx.allowed_boards,
            &parsed_query,
            &ctx.settings.search_ts_config,
            limit,
            offset,
        )
        .await?
    };

    let saved_searches = if ctx.settings.feature_saved_searches
        && let Some(ref sess) = auth.session
    {
        SavedSearchRepo::list_for_user(&state.pool, sess.user.user_id()).await?
    } else {
        Vec::new()
    };
    let saved_vm: Vec<serde_json::Value> = saved_searches
        .into_iter()
        .map(|s| {
            let encoded: String =
                url::form_urlencoded::byte_serialize(s.query_text.as_bytes()).collect();
            serde_json::json!({
                "id": s.id,
                "label": s.label,
                "query_text": s.query_text,
                "url": state.urls.url_for(&format!("/search?q={encoded}")),
            })
        })
        .collect();

    let hits_vm: Vec<serde_json::Value> = hits
        .into_iter()
        .map(|h| {
            serde_json::json!({
                "post_url": state.urls.url_for(&format!("/posts/{}", h.post_id)),
                "topic_title": h.topic_title,
                "author_name": h.author_name_snapshot,
                "snippet_html": h.snippet,
                "created_label": fmt_time(h.created_at).1,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();

    let html = state.themes.load().render(
        &tid,
        "pages/search.html",
        serde_json::json!({
            "site": SiteChrome {
                name: ctx.settings.site_name,
                tagline: "Forum Search".to_string(),
            },
            "theme": theme,
            "page_title": "Search",
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
            "unread_badge": ctx.unread_badge,
            "query": raw_query,
            "has_criteria": has_search_criteria,
            "filter_board": board_filter.unwrap_or_default(),
            "filter_author": author_filter.unwrap_or_default(),
            "filter_after": after_str,
            "filter_before": before_str,
            "filter_title_only": parsed_query.in_title_only,
            "active_sort": sort_str,
            "search_boards": search_boards,
            "min_rating": parsed_query.min_rating.unwrap_or(0),
            "hits": hits_vm,
            "saved_searches": saved_vm,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn members_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<MemberQuery>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let viewer = auth.session.as_ref().map(|s| &s.identity);

    if !eval.can_global(viewer, "members.view") && !eval.can_global(viewer, "members.view_list") {
        return Err(WebError::Forbidden(
            "Member directory access denied.".to_string(),
        ));
    }

    let req_page = parse_page_num(q.page.as_deref());
    let per_page = 50i32;
    let active_sort = match q.sort.as_deref() {
        Some("joined") => "joined",
        Some("name") => "name",
        Some("active") => "active",
        _ => "posts",
    };
    let staff_only = q.filter.as_deref() == Some("staff");
    let active_filter = if staff_only { "staff" } else { "all" };
    let total = UserRepo::count_members_filtered(&state.pool, q.q.as_deref(), staff_only).await?;
    let qs = {
        let mut base_params = url::form_urlencoded::Serializer::new(String::new());
        if let Some(ref s) = q.q
            && !s.trim().is_empty()
        {
            base_params.append_pair("q", s.trim());
        }
        if active_sort != "posts" {
            base_params.append_pair("sort", active_sort);
        }
        if staff_only {
            base_params.append_pair("filter", "staff");
        }
        base_params.finish()
    };
    let members_base_url = if qs.is_empty() {
        state.urls.url_for("/members")
    } else {
        format!("{}?{qs}", state.urls.url_for("/members"))
    };
    let pagination = build_pagination_meta(members_base_url, req_page, total, per_page);
    let offset = (pagination.page - 1) * i64::from(per_page);
    let rows = UserRepo::list_members_filtered(
        &state.pool,
        q.q.as_deref(),
        active_sort,
        staff_only,
        i64::from(per_page),
        offset,
    )
    .await?;

    let hide_avatars = auth.session.as_ref().is_some_and(|s| s.user.hide_avatars);
    let members_vm: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|m| {
            let avatar_url = resolve_mini_avatar_url(
                &state.urls,
                hide_avatars,
                Some(m.id),
                m.has_uploaded_avatar,
                m.avatar_url.as_deref(),
            );
            serde_json::json!({
                "id": m.id,
                "username": m.username,
                "display_name": m.display_name,
                "url": state.urls.url_for(&resource_path("users", m.id, &slugify(&m.username))),
                "group_name": m.group_name,
                "is_staff": m.is_staff,
                "is_admin": m.is_admin,
                "avatar_url": avatar_url,
                "initials": author_initials(&m.display_name),
                "hue": author_avatar_hue(&m.display_name),
                "show_avatar": !hide_avatars,
                "post_count": m.post_count,
                "joined_label": m.created_at.format("%Y-%m-%d").to_string(),
                "last_active_label": m.last_active_at.map(|ts| fmt_time(ts).1).unwrap_or_else(|| "Never".to_string()),
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();

    let html = state.themes.load().render(
        &tid,
        "pages/members.html",
        serde_json::json!({
            "site": SiteChrome {
                name: ctx.settings.site_name,
                tagline: "Member Directory".to_string(),
            },
            "theme": theme,
            "page_title": "Members",
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
            "unread_badge": ctx.unread_badge,
            "search_query": q.q.unwrap_or_default(),
            "active_sort": active_sort,
            "active_filter": active_filter,
            "members": members_vm,
            "pagination": pagination,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn profile_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Path(id_and_slug): Path<String>,
    Query(q): Query<ProfileTabQuery>,
) -> Result<Response, WebError> {
    let Some((uid, supplied_slug)) = parse_id_and_slug(&id_and_slug) else {
        return Err(WebError::NotFound("User not found".to_string()));
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let viewer = auth.session.as_ref().map(|s| &s.identity);

    if !eval.can_global(viewer, "members.view") && !eval.can_global(viewer, "profiles.view") {
        return Err(WebError::Forbidden("Profile access denied.".to_string()));
    }

    let Some(target) = UserRepo::find_by_id(&state.pool, UserId(uid)).await? else {
        return Err(WebError::NotFound("User not found".to_string()));
    };
    let canonical_slug = slugify(&target.username);
    if let Some(redir) = redirect_permanent_if_stale_slug(
        &state.urls,
        "users",
        target.id,
        supplied_slug,
        &canonical_slug,
        None,
    ) {
        return Ok(redir);
    }

    let tab = match q.tab.as_deref() {
        Some("posts") => "posts",
        Some("topics") => "topics",
        Some("bookmarks") => "bookmarks",
        _ => "overview",
    };
    let is_owner = auth
        .session
        .as_ref()
        .is_some_and(|s| s.user.id == target.id);
    let show_bookmarks_tab = is_owner
        && state.is_plugin_enabled("bookmarks").await
        && auth
            .session
            .as_ref()
            .is_some_and(|s| crate::plugin_handlers::can_use_bookmarks(&ctx, &s.identity));
    let posts_view = match q.view.as_deref() {
        Some("compact") => "compact",
        _ => "full",
    };
    let req_page = parse_page_num(q.page.as_deref());
    let posts_per_page: i32 = if tab == "posts" { 15 } else { 10 };
    let topics_per_page: i32 = 20;

    let (groups, custom_fields, posts_total, topics_total) = tokio::try_join!(
        UserRepo::list_user_groups_with_names(
            &state.pool,
            target.user_id(),
            bw_core::types::GroupId(target.primary_group_id),
        ),
        ProfileRepo::get_user_field_values(&state.pool, target.user_id()),
        UserRepo::count_user_posts(&state.pool, target.user_id(), &ctx.allowed_boards),
        UserRepo::count_user_topics(&state.pool, target.user_id(), &ctx.allowed_boards),
    )?;

    let profile_base_url = state
        .urls
        .url_for(&resource_path("users", target.id, &canonical_slug));
    let posts_base_url = if posts_view == "compact" {
        format!("{profile_base_url}?tab=posts&view=compact")
    } else {
        format!("{profile_base_url}?tab=posts")
    };
    let posts_pagination = build_pagination_meta(
        posts_base_url,
        if tab == "posts" { req_page } else { 1 },
        posts_total,
        posts_per_page,
    );
    let topics_pagination = build_pagination_meta(
        format!("{profile_base_url}?tab=topics"),
        if tab == "topics" { req_page } else { 1 },
        topics_total,
        topics_per_page,
    );
    let posts_offset = (posts_pagination.page - 1) * i64::from(posts_per_page);
    let topics_offset = (topics_pagination.page - 1) * i64::from(topics_per_page);

    let (recent_posts, recent_topics) = tokio::try_join!(
        UserRepo::list_user_posts(
            &state.pool,
            target.user_id(),
            &ctx.allowed_boards,
            i64::from(posts_per_page),
            posts_offset,
        ),
        UserRepo::list_user_topics(
            &state.pool,
            target.user_id(),
            &ctx.allowed_boards,
            i64::from(topics_per_page),
            topics_offset,
        ),
    )?;

    let is_ignored = if let Some(ref sess) = auth.session
        && !is_owner
    {
        sqlx::query_scalar::<_, i64>(
            "SELECT 1::bigint FROM user_ignores WHERE user_id = $1 AND ignored_user_id = $2",
        )
        .bind(sess.user.id)
        .bind(target.id)
        .fetch_optional(&state.pool)
        .await
        .map_err(bw_db::error::DbError::from)?
        .is_some()
    } else {
        false
    };

    let posts_vm: Vec<serde_json::Value> = recent_posts
        .into_iter()
        .map(|p| {
            let (created_iso, created_label) = fmt_time(p.created_at);
            serde_json::json!({
                "post_id": p.post_id,
                "post_url": state.urls.url_for(&format!("/posts/{}", p.post_id)),
                "topic_url": state.urls.url_for(&resource_path("topics", p.topic_id, &p.topic_slug)),
                "topic_title": p.topic_title,
                "board_name": p.board_name,
                "board_url": state.urls.url_for(&resource_path("boards", p.board_id, &p.board_slug)),
                "created_iso": created_iso,
                "created_label": created_label,
                "body_html": p.body_html_cache,
            })
        })
        .collect();

    let topics_vm: Vec<serde_json::Value> = recent_topics
        .into_iter()
        .map(|t| {
            serde_json::json!({
                "topic_url": state.urls.url_for(&resource_path("topics", t.id, &t.slug)),
                "title": t.title,
                "reply_count": t.reply_count,
                "view_count": t.view_count,
                "created_label": fmt_time(t.created_at).1,
            })
        })
        .collect();

    let group_vms: Vec<serde_json::Value> = groups
        .into_iter()
        .map(|g| {
            serde_json::json!({
                "name": g.name,
                "badge_color": g.badge_color,
                "variant": if g.is_admin { "admin" } else if g.is_staff { "mod" } else { "member" },
            })
        })
        .collect();

    let fields_vm: Vec<serde_json::Value> = custom_fields
        .into_iter()
        .filter(|f| f.show_on_profile && !f.value.is_empty())
        .map(|f| serde_json::json!({ "name": f.name, "value": f.value }))
        .collect();

    let bookmarks_vm: Vec<serde_json::Value> = if show_bookmarks_tab {
        bw_plugins::bookmarks::BookmarksRepo::list_user_bookmarks(
            &state.pool,
            target.user_id(),
            &ctx.allowed_boards,
            50,
            0,
        )
        .await?
        .into_iter()
        .map(|b| {
            serde_json::json!({
                "post_url": state.urls.url_for(&format!("/posts/{}", b.post_id)),
                "topic_title": b.topic_title,
                "board_name": b.board_name,
                "created_label": fmt_time(b.created_at).1,
            })
        })
        .collect()
    } else {
        Vec::new()
    };

    let viewer_is_staff = auth
        .session
        .as_ref()
        .is_some_and(|s| s.identity.is_staff || s.identity.is_admin);
    let user_staff_notes_vm: Vec<serde_json::Value> = if viewer_is_staff {
        StaffNoteRepo::list_for_target(&state.pool, "user", target.id)
            .await?
            .into_iter()
            .map(|n| {
                serde_json::json!({
                    "id": n.id,
                    "author_name": n.author_name_snapshot,
                    "body": n.body,
                    "created_label": fmt_time(n.created_at).1,
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    let can_pm = !is_owner && auth.session.is_some() && eval.can_global(viewer, "pm.use");

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();

    let html = state.themes.load().render(
        &tid,
        "pages/profile.html",
        serde_json::json!({
            "site": SiteChrome {
                name: ctx.settings.site_name,
                tagline: "Member Profile".to_string(),
            },
            "theme": theme,
            "page_title": target.display_name,
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
            "viewer_is_staff": viewer_is_staff,
            "staff_notes": user_staff_notes_vm,
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "tab": tab,
            "posts_view": posts_view,
            "posts_total": posts_total,
            "posts_pagination": posts_pagination,
            "topics_total": topics_total,
            "topics_pagination": topics_pagination,
            "show_bookmarks_tab": show_bookmarks_tab,
            "bookmarks": bookmarks_vm,
            "profile_base_url": profile_base_url,
            "is_owner": is_owner,
            "is_ignored": is_ignored,
            "can_pm": can_pm,
            "send_pm_url": state.urls.url_for(&format!("/messages/new?to={}", target.username)),
            "ignore_url": state.urls.url_for(&format!("/users/{}/ignore", target.id)),
            "profile": {
                "id": target.id,
                "username": target.username,
                "display_name": target.display_name,
                "custom_title": target.custom_title,
                "post_count": target.post_count,
                "topic_count": target.topic_count,
                "signature_html": target.signature_html_cache,
                "avatar_url": if target.avatar_attachment_id.is_some() {
                    Some(state.urls.url_for(&format!("/avatars/{}", target.id)))
                } else {
                    target.avatar_url.clone()
                },
                "joined_label": target.created_at.format("%Y-%m-%d").to_string(),
                "is_online": PresenceRepo::online_user_ids(
                    &state.pool,
                    &[target.id],
                    viewer_is_staff,
                    auth.session.as_ref().map(|s| s.user.user_id()),
                    ONLINE_WINDOW_MINUTES,
                )
                .await
                .is_ok_and(|set| set.contains(&target.id)),
                "last_active_label": if target.hide_online && !viewer_is_staff && !is_owner {
                    None
                } else {
                    target.last_active_at.map(|ts| fmt_time(ts).1)
                },
            },
            "groups": group_vms,
            "custom_fields": fields_vm,
            "posts": posts_vm,
            "topics": topics_vm,
        }),
    )?;
    Ok(Html(html).into_response())
}
