//! First-party plugin HTTP routes (`/plugins/bookmarks`, `/plugins/bookmarks/toggle`).

use axum::extract::{Extension, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Redirect, Response};
use bw_core::rbac::ViewerIdentity;
use bw_core::types::{AccountStatus, BoardId, PostId};
use bw_db::forum::ForumRepo;
use bw_plugins::bookmarks::BookmarksRepo;
use serde::Deserialize;

use crate::auth_middleware::{AuthContext, verify_csrf};
use crate::error::WebError;
use crate::forum_handlers::{
    SiteChrome, ViewerContext, fmt_time, load_viewer_context, resolve_page_theme,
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
    // Check if any explicit rule exists for any of the user's groups; if none configured, honor default_member_effect (Allow)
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

pub async fn activity_page_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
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

    let allowed_ids: Vec<i64> = ctx.allowed_boards.iter().map(|b| b.0).collect();
    let summary =
        bw_plugins::activity::ActivityRepo::load_panel_summary(&state.pool, &allowed_ids, 30)
            .await?;

    let top_boards: Vec<serde_json::Value> = summary
        .top_boards
        .into_iter()
        .map(|b| {
            serde_json::json!({
                "name": b.name,
                "url": state.urls.url_for(&crate::forum_handlers::resource_path("boards", b.board_id, &b.slug)),
                "posts_count": b.posts_count,
                "topics_count": b.topics_count,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/activity.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Community Activity".to_string() },
            "theme": theme,
            "page_title": "Community Activity",
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
            "viewer_is_staff": auth.session.as_ref().is_some_and(|s| s.identity.is_staff || s.identity.is_admin),
            "unread_badge": ctx.unread_badge,
            "days": summary.days,
            "total_posts": summary.total_posts,
            "total_topics": summary.total_topics,
            "avg_active_users": summary.avg_active_users,
            "total_new_users": summary.total_new_users,
            "sparkline_svg": summary.sparkline_svg,
            "daily": summary.daily,
            "top_boards": top_boards,
        }),
    )?;
    Ok(Html(html).into_response())
}
