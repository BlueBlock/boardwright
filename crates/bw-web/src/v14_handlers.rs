//! Phase 8 (`v1.4`) HTTP handlers:
//! - Saved Searches (`POST /search/save`, `POST /search/saved/{id}/delete`)
//! - Global & per-board Announcements (`/admin/announcements`)
//! - Per-board Topic Templates (`POST /admin/boards/{id}/template`)
//! - Scheduled Topic Auto-Lock (`POST /topics/{id}/auto-lock`)

use axum::extract::{Extension, Form, Path, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Redirect, Response};
use bw_bbcode::{RenderContext, render_markdown};
use bw_core::types::{BoardId, TopicId};
use bw_db::forum::ForumRepo;
use bw_db::moderation::AuditRepo;
use bw_db::v14::{AnnouncementRepo, AutoLockRepo, BoardTemplateRepo, SavedSearchRepo};
use chrono::{Duration, Utc};
use serde::Deserialize;
use sqlx::types::ipnetwork::IpNetwork;

use crate::auth_middleware::{AuthContext, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::error::WebError;
use crate::forum_handlers::{
    SiteChrome, fmt_time, load_viewer_context, resolve_page_theme, resource_path,
};
use crate::security_headers::CspNonce;
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct SaveSearchForm {
    pub _csrf: Option<String>,
    pub label: String,
    pub query_text: String,
}

#[derive(Debug, Deserialize)]
pub struct CsrfForm {
    pub _csrf: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AnnouncementCreateForm {
    pub _csrf: Option<String>,
    pub board_id: Option<String>,
    pub title: String,
    pub body_md: String,
    pub variant: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub duration_hours: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct BoardTemplateForm {
    pub _csrf: Option<String>,
    pub topic_template: String,
}

#[derive(Debug, Deserialize)]
pub struct TopicAutoLockForm {
    pub _csrf: Option<String>,
    /// Hours from now to auto-lock (`0` clears auto-lock).
    pub auto_lock_hours: i64,
}

pub async fn search_save_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Form(form): Form<SaveSearchForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let (settings, _) = state.load_site_metadata().await?;
    if !settings.feature_saved_searches {
        return Err(WebError::NotFound(
            "Saved searches feature is disabled.".to_string(),
        ));
    }
    SavedSearchRepo::create(
        &state.pool,
        sess.user.user_id(),
        &form.label,
        &form.query_text,
    )
    .await?;
    let encoded_q: String =
        url::form_urlencoded::byte_serialize(form.query_text.trim().as_bytes()).collect();
    Ok(Redirect::to(&state.urls.url_for(&format!("/search?q={encoded_q}"))).into_response())
}

pub async fn search_saved_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Form(form): Form<CsrfForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let (settings, _) = state.load_site_metadata().await?;
    if !settings.feature_saved_searches {
        return Err(WebError::NotFound(
            "Saved searches feature is disabled.".to_string(),
        ));
    }
    SavedSearchRepo::delete(&state.pool, id, sess.user.user_id()).await?;
    Ok(Redirect::to(&state.urls.url_for("/search")).into_response())
}

pub async fn admin_announcements_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Admin permission required.".to_string(),
        ));
    }
    let ctx = load_viewer_context(&state, &auth).await?;
    let (announcements, (_, boards)) = tokio::try_join!(
        AnnouncementRepo::list_all(&state.pool),
        ForumRepo::list_categories_and_boards(&state.pool),
    )?;
    let board_names: std::collections::HashMap<i64, String> =
        boards.iter().map(|b| (b.id, b.name.clone())).collect();
    let ann_vm: Vec<serde_json::Value> = announcements
        .into_iter()
        .map(|a| {
            serde_json::json!({
                "id": a.id,
                "scope": a.board_id.and_then(|id| board_names.get(&id).cloned()).unwrap_or_else(|| "Global (All Boards)".to_string()),
                "title": a.title,
                "body_html": a.body_html,
                "variant": a.variant,
                "is_active": a.is_active,
                "ends_label": a.ends_at.map(|t| fmt_time(t).1),
            })
        })
        .collect();
    let boards_vm: Vec<serde_json::Value> = boards
        .into_iter()
        .map(|b| serde_json::json!({ "id": b.id, "name": b.name }))
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let html = state.themes.load().render(
        "default",
        "pages/admin_announcements.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Announcements".to_string() },
            "theme": theme,
            "page_title": "Announcements",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "announcements": ann_vm,
            "boards": boards_vm,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_announcement_create_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<AnnouncementCreateForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Admin permission required.".to_string(),
        ));
    }
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let board_id = form
        .board_id
        .as_deref()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|&id| id > 0)
        .map(BoardId);
    let rendered = render_markdown(form.body_md.trim(), &RenderContext::default()).html;
    let ends_at = form
        .duration_hours
        .filter(|&h| h > 0)
        .map(|h| Utc::now() + Duration::hours(h.min(24 * 365)));

    let ann = AnnouncementRepo::create(
        &state.pool,
        board_id,
        &form.title,
        &rendered,
        form.variant.as_deref().unwrap_or("info"),
        None,
        ends_at,
        Some(sess.user.user_id()),
    )
    .await?;

    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.announcement.create",
        "announcement",
        Some(ann.id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "title": ann.title, "board_id": ann.board_id }),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/announcements")).into_response())
}

pub async fn admin_announcement_toggle_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Form(form): Form<CsrfForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Admin permission required.".to_string(),
        ));
    }
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AnnouncementRepo::toggle_active(&state.pool, id).await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/announcements")).into_response())
}

pub async fn admin_announcement_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Form(form): Form<CsrfForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Admin permission required.".to_string(),
        ));
    }
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AnnouncementRepo::delete(&state.pool, id).await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/announcements")).into_response())
}

pub async fn admin_board_template_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(board_id): Path<i64>,
    Form(form): Form<BoardTemplateForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Admin permission required.".to_string(),
        ));
    }
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    BoardTemplateRepo::set_template(&state.pool, BoardId(board_id), &form.topic_template).await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/boards")).into_response())
}

pub async fn topic_auto_lock_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(topic_id): Path<i64>,
    Form(form): Form<TopicAutoLockForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let Some(topic) = ForumRepo::get_topic(&state.pool, TopicId(topic_id)).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    if !eval.can_board(
        Some(&sess.identity),
        "mod.lock_any",
        BoardId(topic.board_id),
    ) {
        return Err(WebError::Forbidden(
            "Moderator lock permission required.".to_string(),
        ));
    }
    let at = if form.auto_lock_hours <= 0 {
        None
    } else {
        Some(Utc::now() + Duration::hours(form.auto_lock_hours.min(24 * 365)))
    };
    AutoLockRepo::set_auto_lock(&state.pool, TopicId(topic.id), at).await?;
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "mod.topic.auto_lock",
        "topic",
        Some(topic.id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "auto_lock_hours": form.auto_lock_hours }),
    )
    .await?;
    Ok(Redirect::to(
        &state
            .urls
            .url_for(&resource_path("topics", topic.id, &topic.slug)),
    )
    .into_response())
}
