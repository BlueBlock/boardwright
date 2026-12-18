//! Social & discovery HTTP handlers: User Ignore, Topic/Board Watch & `/watched`, Notifications bell.

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use bw_core::types::{BoardId, TopicId, UserId};
use bw_db::social::{IgnoreRepo, NotificationRepo, TopicWatchMode, WatchRepo};
use bw_db::users::UserRepo;
use serde::Deserialize;

use crate::auth_middleware::{AuthContext, verify_csrf};
use crate::error::WebError;
use crate::forum_handlers::{
    SiteChrome, fmt_time, load_viewer_context, resolve_page_theme, resource_path,
};
use crate::security_headers::CspNonce;
use crate::state::AppState;
use crate::url::slugify;

#[derive(Debug, Deserialize)]
pub struct CsrfOnlyForm {
    pub _csrf: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct WatchTopicForm {
    pub _csrf: Option<String>,
    pub mode: String,
    pub next: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct WatchBoardForm {
    pub _csrf: Option<String>,
    pub next: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct NotificationsQuery {
    pub popover: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ReadNotificationForm {
    pub _csrf: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub notification_id: Option<i64>,
    pub next: Option<String>,
}

pub async fn user_ignore_toggle_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(target_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let Some(target) = UserRepo::find_by_id(&state.pool, UserId(target_id)).await? else {
        return Err(WebError::NotFound("User not found".to_string()));
    };
    IgnoreRepo::toggle_ignore(&state.pool, sess.user.user_id(), target.user_id()).await?;
    let url = state.urls.url_for(&resource_path(
        "users",
        target.id,
        &slugify(&target.username),
    ));
    Ok(Redirect::to(&url).into_response())
}

pub async fn user_unignore_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(target_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    IgnoreRepo::unignore_user(&state.pool, sess.user.user_id(), UserId(target_id)).await?;
    Ok(Redirect::to(&state.urls.url_for("/settings/preferences")).into_response())
}

pub async fn topic_watch_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(topic_id): Path<i64>,
    axum::Form(form): axum::Form<WatchTopicForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    let tid = TopicId(topic_id);
    let Some(topic) = bw_db::forum::ForumRepo::get_topic(&state.pool, tid).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    if !ctx
        .evaluator()
        .can_board(Some(&sess.identity), "board.view", BoardId(topic.board_id))
    {
        return Err(WebError::NotFound("Topic not found".to_string()));
    }
    let mode = match form.mode.as_str() {
        "notify" => TopicWatchMode::Notify,
        "unwatch" => TopicWatchMode::Unwatch,
        "hide" => TopicWatchMode::Hide,
        _ => TopicWatchMode::Normal,
    };
    WatchRepo::set_topic_watch_mode(&state.pool, sess.user.user_id(), tid, mode).await?;
    let dest = form
        .next
        .as_deref()
        .filter(|u| state.urls.is_safe_next_url(u))
        .map_or_else(
            || {
                state
                    .urls
                    .url_for(&resource_path("topics", topic.id, &topic.slug))
            },
            ToOwned::to_owned,
        );
    Ok(Redirect::to(&dest).into_response())
}

pub async fn board_watch_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(board_id): Path<i64>,
    axum::Form(form): axum::Form<WatchBoardForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    let bid = BoardId(board_id);
    if !ctx
        .evaluator()
        .can_board(Some(&sess.identity), "board.view", bid)
    {
        return Err(WebError::NotFound("Board not found".to_string()));
    }
    let Some(board) = bw_db::forum::ForumRepo::get_board(&state.pool, bid).await? else {
        return Err(WebError::NotFound("Board not found".to_string()));
    };
    WatchRepo::toggle_board_subscription(&state.pool, sess.user.user_id(), bid).await?;
    let dest = form
        .next
        .as_deref()
        .filter(|u| state.urls.is_safe_next_url(u))
        .map_or_else(
            || {
                state
                    .urls
                    .url_for(&resource_path("boards", board.id, &board.slug))
            },
            ToOwned::to_owned,
        );
    Ok(Redirect::to(&dest).into_response())
}

pub async fn watched_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    let (topics, boards) =
        WatchRepo::list_watched(&state.pool, sess.user.user_id(), &ctx.allowed_boards).await?;

    let topic_vms: Vec<serde_json::Value> = topics
        .into_iter()
        .map(|t| {
            serde_json::json!({
                "id": t.topic_id,
                "title": t.title,
                "url": state.urls.url_for(&resource_path("topics", t.topic_id, &t.slug)),
                "watch_url": state.urls.url_for(&format!("/topics/{}/watch", t.topic_id)),
                "last_post_label": fmt_time(t.last_post_at).1,
            })
        })
        .collect();

    let board_vms: Vec<serde_json::Value> = boards
        .into_iter()
        .map(|b| {
            serde_json::json!({
                "id": b.board_id,
                "name": b.name,
                "url": state.urls.url_for(&resource_path("boards", b.board_id, &b.slug)),
                "watch_url": state.urls.url_for(&format!("/boards/{}/watch", b.board_id)),
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/watched.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Watched Topics & Boards".to_string() },
            "theme": theme,
            "page_title": "Watched",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "unread_badge": ctx.unread_badge,
            "topics": topic_vms,
            "boards": board_vms,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn notifications_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Query(q): Query<NotificationsQuery>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    let is_popover = q.popover.as_deref() == Some("1") || headers.contains_key("hx-request");
    let limit = if is_popover { 10 } else { 50 };
    let rows =
        NotificationRepo::list_notifications(&state.pool, sess.user.user_id(), limit).await?;

    let items: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|n| {
            let link = match n.target_type.as_str() {
                "post" => state.urls.url_for(&format!("/posts/{}", n.target_id)),
                "topic" => state.urls.url_for(&format!("/topics/{}", n.target_id)),
                "pm_conversation" => state.urls.url_for(&format!("/messages/{}", n.target_id)),
                _ => state.urls.url_for("/notifications"),
            };
            let (created_iso, created_label) = fmt_time(n.created_at);
            serde_json::json!({
                "id": n.id,
                "kind": n.kind,
                "actor_name": n.actor_name.unwrap_or_else(|| "System".to_string()),
                "target_type": n.target_type,
                "target_id": n.target_id,
                "url": link,
                "is_read": n.is_read,
                "created_iso": created_iso,
                "created_label": created_label,
            })
        })
        .collect();

    let template = if is_popover {
        "partials/notifications_popover.html"
    } else {
        "pages/notifications.html"
    };
    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        template,
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Notifications".to_string() },
            "theme": theme,
            "page_title": "Notifications",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "unread_badge": ctx.unread_badge,
            "notifications": items,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn notifications_read_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<ReadNotificationForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    if let Some(nid) = form.notification_id {
        NotificationRepo::mark_read(&state.pool, sess.user.user_id(), nid).await?;
    } else {
        NotificationRepo::mark_all_read(&state.pool, sess.user.user_id()).await?;
    }
    let wants_json = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("application/json"));
    if wants_json {
        let cnt = NotificationRepo::unread_count(&state.pool, sess.user.user_id()).await?;
        let badge = if cnt >= 100 {
            "99+".to_string()
        } else {
            cnt.to_string()
        };
        return Ok(Json(serde_json::json!({
            "ok": true,
            "unread_notifs_badge": badge,
        }))
        .into_response());
    }
    let dest = form
        .next
        .as_deref()
        .filter(|u| state.urls.is_safe_next_url(u))
        .map_or_else(|| state.urls.url_for("/notifications"), ToOwned::to_owned);
    Ok(Redirect::to(&dest).into_response())
}
