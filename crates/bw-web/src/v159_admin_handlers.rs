//! Phase 1 (`v1.5.9`) Admin CRUD, Anti-Spam Q&A, Control Tower & Scheduled Tasks handlers (`BP-045`–`BP-050`).

use std::time::Instant;

use axum::extract::{Extension, Form, Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use base64::Engine as _;
use bw_bbcode::{RenderContext, render_markdown};
use bw_core::types::{BoardId, CategoryId, GroupId, UserId};
use bw_db::admin::AdminRepo;
use bw_db::auth::AuthRepo;
use bw_db::jobs::JobsRepo;
use bw_db::moderation::AuditRepo;
use bw_db::settings::SettingsRepo;
use bw_db::v159_admin::AdminControlRepo;
use bytes::Bytes;
use chrono::{Duration, Utc};
use rand::RngCore as _;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use sqlx::types::ipnetwork::IpNetwork;

use crate::auth_middleware::{AuthContext, AuthenticatedSession, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::error::WebError;
use crate::mailer::SmtpMailer;
use crate::state::AppState;
use crate::url::slugify;
use crate::worker::execute_scheduled_task_key;

fn require_admin(auth: &AuthContext) -> Result<&AuthenticatedSession, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized("Sign in required.".to_string()));
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Administrator privileges required.".to_string(),
        ));
    }
    Ok(sess)
}

fn redirect_with_notice(state: &AppState, path: &str, msg: &str) -> Response {
    let mut encoded = String::new();
    for b in msg.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(b));
        } else if b == b' ' {
            encoded.push('+');
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    let sep = if path.contains('?') { '&' } else { '?' };
    Redirect::to(&format!(
        "{}{sep}notice={encoded}",
        state.urls.url_for(path)
    ))
    .into_response()
}

// ---------------------------------------------------------------------------
// Categories & Boards CRUD (BP-046)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct UpdateCategoryForm {
    pub _csrf: Option<String>,
    pub name: String,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub sort_order: Option<i32>,
}

pub async fn admin_update_category_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<UpdateCategoryForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let slug = slugify(&form.name);
    AdminControlRepo::update_category(
        &state.pool,
        CategoryId(id),
        &form.name,
        &slug,
        form.sort_order.unwrap_or(0),
    )
    .await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.category.update",
        "category",
        Some(id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "name": form.name }),
    )
    .await;
    state.invalidate_metadata_cache();
    Ok(Redirect::to(&state.urls.url_for("/admin/boards")).into_response())
}

#[derive(Debug, Deserialize)]
pub struct CsrfOnlyForm {
    pub _csrf: Option<String>,
}

pub async fn admin_delete_category_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminControlRepo::delete_category(&state.pool, CategoryId(id)).await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.category.delete",
        "category",
        Some(id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({}),
    )
    .await;
    state.invalidate_metadata_cache();
    Ok(Redirect::to(&state.urls.url_for("/admin/boards")).into_response())
}

#[derive(Debug, Deserialize)]
pub struct DeleteBoardForm {
    pub _csrf: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub move_topics_to: Option<i64>,
}

pub async fn admin_delete_board_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<DeleteBoardForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let dest = form.move_topics_to.filter(|&v| v > 0).map(BoardId);
    let moved = AdminControlRepo::delete_board_safe(&state.pool, BoardId(id), dest).await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.board.delete",
        "board",
        Some(id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "moved_topics": moved, "dest_board_id": dest.map(|b| b.0) }),
    )
    .await;
    state.invalidate_metadata_cache();
    Ok(Redirect::to(&state.urls.url_for("/admin/boards")).into_response())
}

#[derive(Debug, Deserialize)]
pub struct RemoveBoardModForm {
    pub _csrf: Option<String>,
    pub user_id: i64,
}

pub async fn admin_remove_board_moderator_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(board_id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<RemoveBoardModForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminControlRepo::remove_board_moderator(&state.pool, BoardId(board_id), UserId(form.user_id))
        .await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.board.remove_mod",
        "board",
        Some(board_id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "user_id": form.user_id }),
    )
    .await;
    state.invalidate_metadata_cache();
    Ok(Redirect::to(&state.urls.url_for("/admin/boards")).into_response())
}

// ---------------------------------------------------------------------------
// Groups, Profiles & Visual Permissions Matrix (BP-046)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct UpdateGroupForm {
    pub _csrf: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub badge_color: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub min_posts: Option<i32>,
    pub is_staff: Option<String>,
    pub is_admin: Option<String>,
    pub require_2fa: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub sort_order: Option<i32>,
}

pub async fn admin_update_group_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<UpdateGroupForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminControlRepo::update_group(
        &state.pool,
        GroupId(id),
        &form.name,
        form.description.as_deref().unwrap_or(""),
        form.badge_color.as_deref(),
        form.min_posts,
        form.is_staff.is_some(),
        form.is_admin.is_some(),
        form.require_2fa.is_some(),
        form.sort_order.unwrap_or(0),
    )
    .await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.group.update",
        "group",
        Some(id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "name": form.name }),
    )
    .await;
    state.invalidate_metadata_cache();
    Ok(Redirect::to(&state.urls.url_for("/admin/permissions")).into_response())
}

pub async fn admin_delete_group_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminRepo::delete_group(&state.pool, GroupId(id)).await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.group.delete",
        "group",
        Some(id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({}),
    )
    .await;
    state.invalidate_metadata_cache();
    Ok(Redirect::to(&state.urls.url_for("/admin/permissions")).into_response())
}

#[derive(Debug, Deserialize)]
pub struct RenameProfileForm {
    pub _csrf: Option<String>,
    pub name: String,
}

pub async fn admin_update_profile_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<RenameProfileForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminControlRepo::rename_permission_profile(&state.pool, id, &form.name).await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.profile.update",
        "permission_profile",
        Some(id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "name": form.name }),
    )
    .await;
    state.invalidate_metadata_cache();
    Ok(Redirect::to(&state.urls.url_for("/admin/permissions")).into_response())
}

pub async fn admin_delete_profile_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminControlRepo::delete_permission_profile(&state.pool, id).await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.profile.delete",
        "permission_profile",
        Some(id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({}),
    )
    .await;
    state.invalidate_metadata_cache();
    Ok(Redirect::to(&state.urls.url_for("/admin/permissions")).into_response())
}

/// Batch-saves the visual Global Permissions Matrix (`perm_{group_id}__{key}=allow|deny|inherit`).
pub async fn admin_permissions_matrix_global_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    headers: HeaderMap,
    body: String,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    let pairs: Vec<(String, String)> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    let csrf = pairs
        .iter()
        .find(|(k, _)| k == "_csrf")
        .map(|(_, v)| v.as_str());
    verify_csrf(&state, &headers, sess, csrf)?;

    let mut updated = 0usize;
    for (k, effect) in &pairs {
        if let Some(rest) = k.strip_prefix("perm_")
            && let Some((gid_s, perm_key)) = rest.split_once("__")
            && let Ok(gid) = gid_s.parse::<i64>()
        {
            AdminRepo::set_global_permission(&state.pool, GroupId(gid), perm_key, effect).await?;
            updated += 1;
        }
    }
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.permissions.matrix_global",
        "permissions",
        None,
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "cells_saved": updated }),
    )
    .await;
    state.invalidate_metadata_cache();
    Ok(redirect_with_notice(
        &state,
        "/admin/permissions",
        &format!("Saved {updated} global permission matrix entries."),
    ))
}

/// Batch-saves the visual Board Permissions Matrix (`profile_id` + `perm_{group_id}__{key}=allow|deny|inherit`).
pub async fn admin_permissions_matrix_board_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    headers: HeaderMap,
    body: String,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    let pairs: Vec<(String, String)> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    let csrf = pairs
        .iter()
        .find(|(k, _)| k == "_csrf")
        .map(|(_, v)| v.as_str());
    verify_csrf(&state, &headers, sess, csrf)?;

    let profile_id: i64 = pairs
        .iter()
        .find(|(k, _)| k == "profile_id")
        .and_then(|(_, v)| v.parse::<i64>().ok())
        .ok_or_else(|| WebError::BadRequest("Missing profile_id.".to_string()))?;

    let mut updated = 0usize;
    for (k, effect) in &pairs {
        if let Some(rest) = k.strip_prefix("perm_")
            && let Some((gid_s, perm_key)) = rest.split_once("__")
            && let Ok(gid) = gid_s.parse::<i64>()
        {
            AdminRepo::set_board_permission(
                &state.pool,
                profile_id,
                GroupId(gid),
                perm_key,
                effect,
            )
            .await?;
            updated += 1;
        }
    }
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.permissions.matrix_board",
        "permission_profile",
        Some(profile_id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "cells_saved": updated }),
    )
    .await;
    state.invalidate_metadata_cache();
    Ok(redirect_with_notice(
        &state,
        &format!("/admin/permissions?matrix_profile_id={profile_id}"),
        &format!("Saved {updated} board permission matrix entries."),
    ))
}

// ---------------------------------------------------------------------------
// Users Admin Extras: Secondary Groups, Force Logout, Password Reset (BP-046)
// ---------------------------------------------------------------------------

pub async fn admin_user_secondary_groups_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(user_id): Path<i64>,
    headers: HeaderMap,
    body: String,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    let pairs: Vec<(String, String)> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    let csrf = pairs
        .iter()
        .find(|(k, _)| k == "_csrf")
        .map(|(_, v)| v.as_str());
    verify_csrf(&state, &headers, sess, csrf)?;

    let group_ids: Vec<i64> = pairs
        .iter()
        .filter(|(k, _)| k == "group_id")
        .filter_map(|(_, v)| v.parse::<i64>().ok())
        .collect();
    AdminControlRepo::set_user_secondary_groups(&state.pool, UserId(user_id), &group_ids).await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.user.secondary_groups",
        "user",
        Some(user_id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "group_ids": group_ids }),
    )
    .await;
    Ok(redirect_with_notice(
        &state,
        "/admin/users",
        "Updated user secondary groups.",
    ))
}

pub async fn admin_user_force_logout_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(user_id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let revoked = AdminControlRepo::force_logout_user(&state.pool, UserId(user_id)).await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.user.force_logout",
        "user",
        Some(user_id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "sessions_revoked": revoked }),
    )
    .await;
    Ok(redirect_with_notice(
        &state,
        "/admin/users",
        &format!("Revoked {revoked} active session(s) for user #{user_id}."),
    ))
}

pub async fn admin_user_reset_password_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(user_id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let mut raw_bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut raw_bytes);
    let raw_token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw_bytes);
    let token_hash = Sha256::digest(raw_token.as_bytes()).to_vec();
    let expires = Utc::now() + Duration::hours(2);
    AuthRepo::create_auth_token(
        &state.pool,
        &token_hash,
        UserId(user_id),
        "password_reset",
        serde_json::json!({}),
        expires,
    )
    .await?;
    let reset_url = format!(
        "{}{}?token={raw_token}",
        state.urls.public_url.trim_end_matches('/'),
        state.urls.url_for("/password-reset/confirm")
    );
    if let Ok(Some(target_user)) =
        bw_db::users::UserRepo::find_by_id(&state.pool, UserId(user_id)).await
        && state.config.smtp.enabled
    {
        let _ = JobsRepo::enqueue(
            &state.pool,
            "mail.send",
            serde_json::json!({
                "to": target_user.email,
                "subject": "Password reset requested by administrator",
                "body": format!("An administrator initiated a password reset for your account. Open this link within 2 hours:\n\n{reset_url}")
            }),
            5,
            None,
            3,
        )
        .await;
    }
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.user.password_reset_initiated",
        "user",
        Some(user_id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "smtp_queued": state.config.smtp.enabled }),
    )
    .await;
    Ok(redirect_with_notice(
        &state,
        "/admin/users",
        &format!("Password reset link generated for user #{user_id} (valid 2h): {reset_url}"),
    ))
}

// ---------------------------------------------------------------------------
// Prefixes, Reactions & Announcements Edit/Delete (BP-046)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct UpdatePrefixForm {
    pub _csrf: Option<String>,
    pub name: String,
    pub css_class: Option<String>,
    pub badge_color: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub sort_order: Option<i32>,
}

pub async fn admin_update_prefix_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<UpdatePrefixForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminControlRepo::update_topic_prefix(
        &state.pool,
        id,
        &form.name,
        form.css_class.as_deref().unwrap_or(""),
        form.badge_color.as_deref(),
        form.sort_order.unwrap_or(0),
    )
    .await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.prefix.update",
        "topic_prefix",
        Some(id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "name": form.name }),
    )
    .await;
    Ok(Redirect::to(&state.urls.url_for("/admin/fields")).into_response())
}

#[derive(Debug, Deserialize)]
pub struct ToggleReactionForm {
    pub _csrf: Option<String>,
    pub is_enabled: Option<String>,
}

pub async fn admin_toggle_reaction_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(key): Path<String>,
    headers: HeaderMap,
    Form(form): Form<ToggleReactionForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let enable = form.is_enabled.as_deref() == Some("1");
    AdminControlRepo::toggle_reaction_type(&state.pool, &key, enable).await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.reaction.toggle",
        "reaction",
        None,
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "reaction_key": key, "is_enabled": enable }),
    )
    .await;
    Ok(Redirect::to(&state.urls.url_for("/admin/fields")).into_response())
}

pub async fn admin_delete_reaction_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(key): Path<String>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminControlRepo::delete_reaction_type(&state.pool, &key).await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.reaction.delete",
        "reaction",
        None,
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "reaction_key": key }),
    )
    .await;
    Ok(Redirect::to(&state.urls.url_for("/admin/fields")).into_response())
}

#[derive(Debug, Deserialize)]
pub struct UpdateAnnouncementForm {
    pub _csrf: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub board_id: Option<i64>,
    pub title: String,
    pub body_md: String,
    pub variant: Option<String>,
}

pub async fn admin_update_announcement_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<UpdateAnnouncementForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let board_id = form.board_id.filter(|&v| v > 0);
    let rendered = {
        let rctx = RenderContext {
            base_path: &state.urls.base_path,
            ..RenderContext::default()
        };
        render_markdown(&form.body_md, &rctx).html
    };
    AdminControlRepo::update_announcement(
        &state.pool,
        id,
        board_id,
        &form.title,
        &rendered,
        form.variant.as_deref().unwrap_or("info"),
    )
    .await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.announcement.update",
        "announcement",
        Some(id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "title": form.title }),
    )
    .await;
    Ok(Redirect::to(&state.urls.url_for("/admin/announcements")).into_response())
}

// ---------------------------------------------------------------------------
// Registration Anti-Spam Q&A CRUD (BP-047)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct QaCreateForm {
    pub _csrf: Option<String>,
    pub question: String,
    pub accepted_answers: String,
}

pub async fn admin_create_qa_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<QaCreateForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let rec =
        AdminControlRepo::create_qa_challenge(&state.pool, &form.question, &form.accepted_answers)
            .await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.qa.create",
        "registration_qa",
        Some(rec.id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "question": rec.question }),
    )
    .await;
    Ok(Redirect::to(&state.urls.url_for("/admin/settings#section-antispam")).into_response())
}

#[derive(Debug, Deserialize)]
pub struct QaUpdateForm {
    pub _csrf: Option<String>,
    pub question: String,
    pub accepted_answers: String,
    pub is_active: Option<String>,
}

pub async fn admin_update_qa_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<QaUpdateForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminControlRepo::update_qa_challenge(
        &state.pool,
        id,
        &form.question,
        &form.accepted_answers,
        form.is_active.is_some(),
    )
    .await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.qa.update",
        "registration_qa",
        Some(id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "is_active": form.is_active.is_some() }),
    )
    .await;
    Ok(Redirect::to(&state.urls.url_for("/admin/settings#section-antispam")).into_response())
}

pub async fn admin_delete_qa_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminControlRepo::delete_qa_challenge(&state.pool, id).await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.qa.delete",
        "registration_qa",
        Some(id),
        Some(IpNetwork::from(ip)),
        serde_json::json!({}),
    )
    .await;
    Ok(Redirect::to(&state.urls.url_for("/admin/settings#section-antispam")).into_response())
}

// ---------------------------------------------------------------------------
// Control Tower & Scheduled Maintenance Actions (BP-049 / BP-050)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ScheduleUpdateForm {
    pub _csrf: Option<String>,
    pub enabled: Option<String>,
    pub interval_seconds: i32,
}

pub async fn admin_schedule_update_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(task_key): Path<String>,
    headers: HeaderMap,
    Form(form): Form<ScheduleUpdateForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let enabled = form.enabled.is_some();
    AdminControlRepo::update_scheduled_task(&state.pool, &task_key, enabled, form.interval_seconds)
        .await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.schedule.update",
        "scheduled_task",
        None,
        Some(IpNetwork::from(ip)),
        serde_json::json!({
            "task_key": task_key,
            "enabled": enabled,
            "interval_seconds": form.interval_seconds
        }),
    )
    .await;
    Ok(redirect_with_notice(
        &state,
        "/admin/maintenance",
        &format!("Updated schedule for '{task_key}'."),
    ))
}

pub async fn admin_schedule_run_now_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    Path(task_key): Path<String>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let started = Instant::now();
    let outcome = execute_scheduled_task_key(&state, &task_key).await;
    let elapsed_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
    let _ = AdminControlRepo::complete_scheduled_task(
        &state.pool,
        &task_key,
        elapsed_ms,
        match &outcome {
            Ok(_) => Ok(()),
            Err(e) => Err(e.as_str()),
        },
    )
    .await;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.schedule.run_now",
        "scheduled_task",
        None,
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "task_key": task_key, "duration_ms": elapsed_ms, "ok": outcome.is_ok() }),
    )
    .await;
    let msg = match outcome {
        Ok(summary) => format!("Task '{task_key}' completed in {elapsed_ms}ms: {summary}"),
        Err(e) => format!("Task '{task_key}' failed ({elapsed_ms}ms): {e}"),
    };
    Ok(redirect_with_notice(&state, "/admin/maintenance", &msg))
}

pub async fn admin_test_storage_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let probe_key = format!("_healthcheck/probe-{}.txt", Utc::now().timestamp_millis());
    let payload = Bytes::from_static(b"boardwright-storage-probe");
    let started = Instant::now();
    let test_res: Result<(), String> = async {
        state
            .blob_store
            .put(&probe_key, payload.clone())
            .await
            .map_err(|e| format!("put failed: {e}"))?;
        let got = state
            .blob_store
            .get(&probe_key)
            .await
            .map_err(|e| format!("get failed: {e}"))?;
        let _ = state.blob_store.delete(&probe_key).await;
        if got.as_deref() != Some(payload.as_ref()) {
            return Err("round-trip read mismatch".to_string());
        }
        Ok(())
    }
    .await;
    let elapsed = started.elapsed().as_millis();
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.maintenance.test_storage",
        "storage",
        None,
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "ok": test_res.is_ok(), "duration_ms": elapsed }),
    )
    .await;
    let msg = match test_res {
        Ok(()) => format!("Storage round-trip check succeeded in {elapsed}ms."),
        Err(e) => format!("Storage check failed: {e}"),
    };
    Ok(redirect_with_notice(&state, "/admin/maintenance", &msg))
}

pub async fn admin_test_smtp_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    if !state.config.smtp.enabled {
        return Ok(redirect_with_notice(
            &state,
            "/admin/maintenance",
            "SMTP mailer is disabled in boardwright.toml.",
        ));
    }
    let mailer = SmtpMailer::new(state.config.smtp.clone());
    let send_res = mailer
        .send_plain_email(
            &sess.user.email,
            "Boardwright SMTP Test Message",
            "This test message confirms your Boardwright SMTP settings are working.",
        )
        .await;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.maintenance.test_smtp",
        "smtp",
        None,
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "ok": send_res.is_ok() }),
    )
    .await;
    let msg = match send_res {
        Ok(()) => format!("Sent test email to {}.", sess.user.email),
        Err(e) => format!("SMTP test failed: {e}"),
    };
    Ok(redirect_with_notice(&state, "/admin/maintenance", &msg))
}

pub async fn admin_retry_dead_jobs_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let count = AdminControlRepo::retry_dead_jobs(&state.pool).await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.maintenance.retry_dead_jobs",
        "jobs",
        None,
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "requeued": count }),
    )
    .await;
    Ok(redirect_with_notice(
        &state,
        "/admin/maintenance",
        &format!("Re-queued {count} dead background job(s)."),
    ))
}

pub async fn admin_prune_jobs_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let settings = SettingsRepo::load_all(&state.pool).await?;
    let (c, d) = AdminControlRepo::prune_jobs_history(
        &state.pool,
        settings.jobs_completed_retention_days,
        settings.jobs_dead_retention_days,
    )
    .await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.maintenance.prune_jobs",
        "jobs",
        None,
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "completed_pruned": c, "dead_pruned": d }),
    )
    .await;
    Ok(redirect_with_notice(
        &state,
        "/admin/maintenance",
        &format!("Pruned {c} completed and {d} dead job(s)."),
    ))
}

pub async fn admin_db_analyze_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let count = AdminControlRepo::run_safe_analyze(&state.pool).await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.maintenance.db_analyze",
        "database",
        None,
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "tables_analyzed": count }),
    )
    .await;
    Ok(redirect_with_notice(
        &state,
        "/admin/maintenance",
        &format!("Ran non-blocking ANALYZE across {count} core tables."),
    ))
}

#[derive(Debug, Deserialize)]
pub struct PurgeEmbedForm {
    pub _csrf: Option<String>,
    pub target: String,
}

pub async fn admin_purge_embed_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<PurgeEmbedForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let target = form.target.trim();
    if target.is_empty() {
        return Ok(redirect_with_notice(
            &state,
            "/admin/maintenance",
            "Provide an embed URL or 64-char SHA-256 hash to purge.",
        ));
    }
    let hash_bytes = if target.len() == 64 && target.bytes().all(|b| b.is_ascii_hexdigit()) {
        hex::decode(target).unwrap_or_default()
    } else {
        Sha256::digest(target.as_bytes()).to_vec()
    };
    let thumb_key: Option<String> = sqlx::query_scalar(
        "DELETE FROM plg_embeds_cache WHERE url_hash = $1 RETURNING thumbnail_key",
    )
    .bind(&hash_bytes)
    .fetch_optional(&state.pool)
    .await
    .ok()
    .flatten()
    .flatten();
    if let Some(k) = thumb_key
        && !k.is_empty()
    {
        let _ = state.blob_store.delete(&k).await;
    }
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.maintenance.purge_embed",
        "embed_cache",
        None,
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "target": target }),
    )
    .await;
    Ok(redirect_with_notice(
        &state,
        "/admin/maintenance",
        "Purged cached embed entry (and local thumbnail if present).",
    ))
}

pub async fn admin_prune_orphan_blobs_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let mut removed = 0usize;
    if let Ok(keys) = JobsRepo::prune_abandoned_attachments(&state.pool, 1).await {
        for (sk, tk) in keys {
            let _ = state.blob_store.delete(&sk).await;
            if let Some(t) = tk {
                let _ = state.blob_store.delete(&t).await;
            }
            removed += 1;
        }
    }
    if let Ok(exp_keys) = AdminControlRepo::prune_expired_exports(&state.pool).await {
        for k in exp_keys {
            let _ = state.blob_store.delete(&k).await;
            removed += 1;
        }
    }
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.maintenance.prune_orphan_blobs",
        "storage",
        None,
        Some(IpNetwork::from(ip)),
        serde_json::json!({ "removed": removed }),
    )
    .await;
    Ok(redirect_with_notice(
        &state,
        "/admin/maintenance",
        &format!("Pruned {removed} abandoned attachment / expired export blob(s)."),
    ))
}
