//! First-party plugin HTTP routes (`/plugins/bookmarks`, `/plugins/activity`, `/who`).

use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use bw_core::rbac::ViewerIdentity;
use bw_core::types::{AccountStatus, BoardId, PostId};
use bw_db::forum::ForumRepo;
use bw_db::presence::{ONLINE_WINDOW_MINUTES, OnlineSnapshot, PresenceRepo};
use bw_db::settings::{GuestDisplayMode, SiteSettings};
use bw_plugins::activity::{ActivityRepo, render_samples_svg};
use bw_plugins::bookmarks::BookmarksRepo;
use serde::Deserialize;

use crate::auth_middleware::{AuthContext, verify_csrf};
use crate::error::WebError;
use crate::forum_handlers::{
    SiteChrome, ViewerContext, fmt_time, load_viewer_context, resolve_page_theme, resource_path,
};
use crate::security_headers::CspNonce;
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct ToggleBookmarkForm {
    pub _csrf: Option<String>,
    pub post_id: i64,
    pub note: Option<String>,
    pub next: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct WhoQuery {
    pub filter: Option<String>,
    pub partial: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ActivityQuery {
    pub tab: Option<String>,
    pub range: Option<String>,
    pub year: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ActivityCsvQuery {
    pub dataset: Option<String>,
}

/// Converts a live `OnlineSnapshot` into a template-ready JSON view model honoring
/// `guest_display_mode`, custom labels, and staff visibility of hidden members.
pub fn build_online_snapshot_vm(
    state: &AppState,
    snap: &OnlineSnapshot,
    settings: &SiteSettings,
    viewer_is_staff: bool,
) -> serde_json::Value {
    let members: Vec<serde_json::Value> = snap
        .members
        .iter()
        .map(|m| {
            serde_json::json!({
                "user_id": m.user_id,
                "username": m.username,
                "display_name": m.display_name,
                "url": state.urls.url_for(&resource_path("users", m.user_id, &m.username)),
                "group_name": m.group_name,
                "group_color": m.group_color,
                "is_hidden": m.is_hidden,
            })
        })
        .collect();

    let show_guests = settings.guest_display_mode == GuestDisplayMode::Label;
    let total_shown = if show_guests {
        snap.total_members_online + snap.spiders_online + snap.guests_online
    } else {
        snap.total_members_online
    };

    serde_json::json!({
        "window_minutes": ONLINE_WINDOW_MINUTES,
        "members": members,
        "visible_members_count": snap.visible_members_count,
        "hidden_members_count": if viewer_is_staff { snap.hidden_members_count } else { 0 },
        "total_members_online": snap.total_members_online,
        "show_guests": show_guests,
        "spiders_online": snap.spiders_online,
        "guests_online": snap.guests_online,
        "spider_label": settings.guest_display_spider_label,
        "unknown_label": settings.guest_display_unknown_label,
        "total_shown": total_shown,
        "peak_today_members": snap.peak_today_members,
        "peak_today_label": snap.peak_today_at.map(|ts| fmt_time(ts).1),
        "peak_ever_members": snap.peak_ever_members,
        "peak_ever_label": snap.peak_ever_at.map(|ts| fmt_time(ts).1),
        "who_url": state.urls.url_for("/who"),
        "activity_url": state.urls.url_for("/plugins/activity"),
    })
}

#[must_use]
pub fn can_use_bookmarks(ctx: &ViewerContext, identity: &ViewerIdentity) -> bool {
    if identity.status != AccountStatus::Active || identity.has_full_ban {
        return false;
    }
    if identity.is_admin {
        return true;
    }
    if ctx.evaluator().can_global(Some(identity), "bookmarks.use") {
        return true;
    }
    let has_explicit_rule = identity.effective_group_ids.iter().any(|gid| {
        ctx.snapshot
            .global_rules
            .contains_key(&(*gid, "bookmarks.use".to_string()))
    });
    !has_explicit_rule
}

pub async fn bookmarks_list_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("bookmarks").await {
        return Err(WebError::NotFound("Plugin disabled".to_string()));
    }
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    if !can_use_bookmarks(&ctx, &sess.identity) {
        return Err(WebError::Forbidden(
            "Bookmarks permission required.".to_string(),
        ));
    }

    let items = BookmarksRepo::list_user_bookmarks(
        &state.pool,
        sess.user.user_id(),
        &ctx.allowed_boards,
        50,
        0,
    )
    .await?;

    let vms: Vec<serde_json::Value> = items
        .into_iter()
        .map(|b| {
            serde_json::json!({
                "post_id": b.post_id,
                "post_url": state.urls.url_for(&format!("/posts/{}", b.post_id)),
                "topic_title": b.topic_title,
                "board_name": b.board_name,
                "author_name": b.author_name_snapshot,
                "note": b.note,
                "created_label": fmt_time(b.created_at).1,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/bookmarks.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Personal Bookmarks".to_string() },
            "theme": theme,
            "page_title": "My Bookmarks",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "viewer_is_staff": sess.identity.is_staff || sess.identity.is_admin,
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "bookmarks": vms,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn bookmarks_toggle_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<ToggleBookmarkForm>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("bookmarks").await {
        return Err(WebError::NotFound("Plugin disabled".to_string()));
    }
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    if !can_use_bookmarks(&ctx, &sess.identity) {
        return Err(WebError::Forbidden(
            "Bookmarks permission required.".to_string(),
        ));
    }

    let Some(post) = ForumRepo::get_post(&state.pool, PostId(form.post_id)).await? else {
        return Err(WebError::NotFound("Post not found".to_string()));
    };
    if post.deleted_at.is_some()
        || !post.is_approved
        || !ctx
            .evaluator()
            .can_board(Some(&sess.identity), "board.view", BoardId(post.board_id))
    {
        return Err(WebError::NotFound("Post not found".to_string()));
    }

    let note = form.note.as_deref().unwrap_or("");
    BookmarksRepo::toggle_bookmark(&state.pool, sess.user.user_id(), PostId(post.id), note).await?;

    let dest = form
        .next
        .as_deref()
        .filter(|u| state.urls.is_safe_next_url(u))
        .map_or_else(
            || state.urls.url_for(&format!("/posts/{}", post.id)),
            ToOwned::to_owned,
        );
    Ok(Redirect::to(&dest).into_response())
}

/// Live Who's Online directory (`/who`), strictly RBAC-filtered and honoring `hide_online`
/// plus configurable Guest Display Mode (`hide` vs `label`).
pub async fn who_online_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<WhoQuery>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    if auth.session.is_none()
        && (!ctx.settings.allow_guest_access || ctx.settings.hide_stats_from_guests)
    {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    }

    let viewer_is_admin = auth.session.as_ref().is_some_and(|s| s.identity.is_admin);
    let viewer_is_staff = auth
        .session
        .as_ref()
        .is_some_and(|s| s.identity.is_staff || s.identity.is_admin);
    let filter = match query.filter.as_deref() {
        Some("members") => "members",
        Some("guests") if ctx.settings.guest_display_mode == GuestDisplayMode::Label => "guests",
        _ => "all",
    };

    let (snap, rows) = tokio::try_join!(
        PresenceRepo::load_online_snapshot(
            &state.pool,
            viewer_is_staff,
            ctx.settings.guest_display_mode,
            ONLINE_WINDOW_MINUTES,
        ),
        PresenceRepo::list_who_online(
            &state.pool,
            viewer_is_staff,
            &ctx.allowed_boards,
            ctx.settings.guest_display_mode,
            &ctx.settings.guest_display_spider_label,
            &ctx.settings.guest_display_unknown_label,
            filter,
            ONLINE_WINDOW_MINUTES,
        ),
    )?;

    let online_vm = build_online_snapshot_vm(&state, &snap, &ctx.settings, viewer_is_staff);
    let rows_vm: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|r| {
            let user_url = match (r.user_id, r.username.as_deref()) {
                (Some(uid), Some(uname)) => {
                    Some(state.urls.url_for(&resource_path("users", uid, uname)))
                }
                (Some(uid), None) => Some(state.urls.url_for(&format!("/users/{uid}"))),
                _ => None,
            };
            let loc_url = r.location_url.map(|p| state.urls.url_for(&p));
            let (last_iso, last_label) = fmt_time(r.last_seen_at);
            serde_json::json!({
                "kind": r.kind,
                "display_name": r.display_name,
                "user_url": user_url,
                "group_name": r.group_name,
                "group_color": r.group_color,
                "is_hidden": r.is_hidden,
                "location_label": r.location_label,
                "location_url": loc_url,
                "last_seen_iso": last_iso,
                "last_seen_label": last_label,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let (updated_iso, updated_label) = fmt_time(chrono::Utc::now());

    if query.partial.as_deref() == Some("1") {
        let html = state.themes.load().render(
            &tid,
            "partials/who_body.html",
            serde_json::json!({
                "theme": theme,
                "viewer_is_staff": viewer_is_staff,
                "filter": filter,
                "online": online_vm,
                "rows": rows_vm,
                "updated_iso": updated_iso,
                "updated_label": updated_label,
            }),
        )?;
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        return Ok((StatusCode::OK, headers, Html(html)).into_response());
    }

    let html = state.themes.load().render(
        &tid,
        "pages/who.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Who's Online".to_string() },
            "theme": theme,
            "page_title": "Who's Online",
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": viewer_is_admin,
            "viewer_is_staff": viewer_is_staff,
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "filter": filter,
            "online": online_vm,
            "rows": rows_vm,
            "updated_iso": updated_iso,
            "updated_label": updated_label,
        }),
    )?;
    Ok(Html(html).into_response())
}

/// Tabbed Activity Statistics Center (`/plugins/activity?tab=overview|history|boards|rhythm`).
pub async fn activity_page_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<ActivityQuery>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("activity").await {
        return Err(WebError::NotFound(
            "Activity plugin is disabled".to_string(),
        ));
    }
    let ctx = load_viewer_context(&state, &auth).await?;
    if auth.session.is_none()
        && (!ctx.settings.allow_guest_access || ctx.settings.hide_stats_from_guests)
    {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    }

    let viewer_is_admin = auth.session.as_ref().is_some_and(|s| s.identity.is_admin);
    let viewer_is_staff = auth
        .session
        .as_ref()
        .is_some_and(|s| s.identity.is_staff || s.identity.is_admin);
    let allowed_ids: Vec<i64> = ctx.allowed_boards.iter().map(|b| b.0).collect();

    let tab = match query.tab.as_deref() {
        Some("history") => "history",
        Some("boards") => "boards",
        Some("rhythm") => "rhythm",
        _ => "overview",
    };

    let range_raw = query.range.as_deref().unwrap_or("30");
    let range_days: i32 = match range_raw {
        "7" => 7,
        "14" => 14,
        "90" => 90,
        "365" => 365,
        _ => 30,
    };
    let boards_days_opt: Option<i32> = match range_raw {
        "all" => None,
        "30" => Some(30),
        "90" => Some(90),
        "365" => Some(365),
        _ => None,
    };
    let selected_year = query
        .year
        .as_deref()
        .and_then(|s| s.parse::<i32>().ok())
        .filter(|&y| (1990..=2100).contains(&y));

    let (summary, online_snap, sampler_health) = tokio::try_join!(
        ActivityRepo::load_panel_summary(&state.pool, &allowed_ids, range_days),
        PresenceRepo::load_online_snapshot(
            &state.pool,
            viewer_is_staff,
            ctx.settings.guest_display_mode,
            ONLINE_WINDOW_MINUTES,
        ),
        ActivityRepo::load_sampler_health(&state.pool),
    )?;

    let online_vm = build_online_snapshot_vm(&state, &online_snap, &ctx.settings, viewer_is_staff);
    let top_boards: Vec<serde_json::Value> = summary
        .top_boards
        .into_iter()
        .map(|b| {
            serde_json::json!({
                "board_id": b.board_id,
                "name": b.name,
                "url": state.urls.url_for(&resource_path("boards", b.board_id, &b.slug)),
                "history_url": state.urls.url_for(&format!("/plugins/activity/boards/{}", b.board_id)),
                "posts_count": b.posts_count,
                "topics_count": b.topics_count,
            })
        })
        .collect();

    let (samples_svg, top_posters_vm) = if tab == "overview" {
        let (samples, posters) = tokio::try_join!(
            ActivityRepo::load_online_samples(&state.pool, 24 * 7),
            ActivityRepo::load_top_posters(&state.pool, &allowed_ids, Some(range_days), 10),
        )?;
        let posters_vm: Vec<serde_json::Value> = posters
            .into_iter()
            .map(|p| {
                serde_json::json!({
                    "display_name": p.display_name,
                    "username": p.username,
                    "url": state.urls.url_for(&resource_path("users", p.user_id, &p.username)),
                    "posts_count": p.posts_count,
                    "topics_count": p.topics_count,
                })
            })
            .collect();
        (Some(render_samples_svg(&samples)), posters_vm)
    } else {
        (None, Vec::new())
    };

    let history_vm = if tab == "history" {
        Some(ActivityRepo::load_monthly_history(&state.pool, &allowed_ids, selected_year).await?)
    } else {
        None
    };

    let boards_breakdown_vm: Vec<serde_json::Value> = if tab == "boards" {
        ActivityRepo::load_boards_breakdown(&state.pool, &allowed_ids, boards_days_opt)
            .await?
            .into_iter()
            .map(|b| {
                serde_json::json!({
                    "board_id": b.board_id,
                    "name": b.name,
                    "url": state.urls.url_for(&resource_path("boards", b.board_id, &b.slug)),
                    "history_url": state.urls.url_for(&format!("/plugins/activity/boards/{}", b.board_id)),
                    "posts_count": b.posts_count,
                    "topics_count": b.topics_count,
                    "active_users_count": b.active_users_count,
                    "share_pct": b.share_pct,
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    let rhythm_vm = if tab == "rhythm" {
        Some(ActivityRepo::load_rhythm_heatmap(&state.pool, &allowed_ids).await?)
    } else {
        None
    };

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/activity.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Activity Statistics".to_string() },
            "theme": theme,
            "page_title": "Activity Statistics",
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": viewer_is_admin,
            "viewer_is_staff": viewer_is_staff,
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "tab": tab,
            "range_raw": range_raw,
            "days": summary.days,
            "show_registers": ctx.settings.activity_show_registers,
            "total_posts": summary.total_posts,
            "total_topics": summary.total_topics,
            "avg_active_users": summary.avg_active_users,
            "total_new_users": summary.total_new_users,
            "sparkline_svg": summary.sparkline_svg,
            "samples_svg": samples_svg,
            "daily": summary.daily,
            "top_boards": top_boards,
            "top_posters": top_posters_vm,
            "online": online_vm,
            "history": history_vm,
            "boards_breakdown": boards_breakdown_vm,
            "rhythm": rhythm_vm,
            "sampler_health": {
                "last_sampled_label": sampler_health.last_sampled_at.map(|ts| fmt_time(ts).1),
                "total_samples": sampler_health.total_samples,
                "months_indexed": sampler_health.months_indexed,
                "board_months_indexed": sampler_health.board_months_indexed,
            },
        }),
    )?;
    Ok(Html(html).into_response())
}

/// Per-board all-time monthly history page (`/plugins/activity/boards/{board_id}`),
/// strictly enforcing `board.view` RBAC so restricted boards are never leaked.
pub async fn activity_board_detail_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Path(board_id): Path<i64>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("activity").await {
        return Err(WebError::NotFound(
            "Activity plugin is disabled".to_string(),
        ));
    }
    let ctx = load_viewer_context(&state, &auth).await?;
    if auth.session.is_none()
        && (!ctx.settings.allow_guest_access || ctx.settings.hide_stats_from_guests)
    {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    }

    let bid = BoardId(board_id);
    if !ctx.allowed_boards.contains(&bid) {
        return Err(WebError::NotFound("Board not found".to_string()));
    }

    let Some(detail) = ActivityRepo::load_board_monthly_history(&state.pool, board_id).await?
    else {
        return Err(WebError::NotFound("Board not found".to_string()));
    };

    let posters_vm: Vec<serde_json::Value> = detail
        .top_posters
        .into_iter()
        .map(|p| {
            serde_json::json!({
                "display_name": p.display_name,
                "username": p.username,
                "url": state.urls.url_for(&resource_path("users", p.user_id, &p.username)),
                "posts_count": p.posts_count,
                "topics_count": p.topics_count,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let board_url = state.urls.url_for(&resource_path(
        "boards",
        detail.board_id,
        &detail.board_slug,
    ));
    let html = state.themes.load().render(
        &tid,
        "pages/activity_board.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Board Activity History".to_string() },
            "theme": theme,
            "page_title": format!("{} — Board Activity History", detail.board_name),
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
            "viewer_is_staff": auth.session.as_ref().is_some_and(|s| s.identity.is_staff || s.identity.is_admin),
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "board_name": detail.board_name,
            "board_url": board_url,
            "total_posts": detail.total_posts,
            "total_topics": detail.total_topics,
            "peak_month": detail.peak_month,
            "peak_month_posts": detail.peak_month_posts,
            "chart_svg": detail.chart_svg,
            "months": detail.months,
            "top_posters": posters_vm,
        }),
    )?;
    Ok(Html(html).into_response())
}

/// Admin-only UTF-8 CSV export (`/plugins/activity/export.csv?dataset=overview|history|boards|rhythm|samples`).
pub async fn activity_export_csv_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<ActivityCsvQuery>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("activity").await {
        return Err(WebError::NotFound(
            "Activity plugin is disabled".to_string(),
        ));
    }
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Administrator privileges required for CSV export.".to_string(),
        ));
    }

    let ctx = load_viewer_context(&state, &auth).await?;
    let allowed_ids: Vec<i64> = ctx.allowed_boards.iter().map(|b| b.0).collect();
    let dataset = query.dataset.as_deref().unwrap_or("history");
    let (filename, csv_body) = ActivityRepo::export_csv(
        &state.pool,
        &allowed_ids,
        dataset,
        ctx.settings.activity_show_registers,
    )
    .await?;

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, cd);
    }
    Ok((StatusCode::OK, headers, csv_body).into_response())
}
