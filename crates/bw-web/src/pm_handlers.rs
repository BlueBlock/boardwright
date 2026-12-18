//! Threaded Private Message handlers (`/messages`, `/messages/new`, `/messages/{id}`).

use std::collections::HashSet;

use axum::extract::{Extension, Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Redirect, Response};
use bw_bbcode::{RenderContext, render_bbcode, render_markdown};
use bw_core::rbac::PermissionEffect;
use bw_core::types::{AttachmentId, BodyFormat};
use bw_db::media::MediaRepo;
use bw_db::pm::{CreatePmInput, PmFolder, PmRepo, ReplyPmInput};
use bw_db::users::UserRepo;
use serde::Deserialize;
use sqlx::types::ipnetwork::IpNetwork;

use crate::auth_middleware::{AuthContext, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::error::WebError;
use crate::forum_handlers::{
    SiteChrome, fmt_time, load_viewer_context, resolve_page_theme, resource_path,
};
use crate::security_headers::CspNonce;
use crate::state::{AppState, LiveEvent};
use crate::url::slugify;

#[derive(Debug, Deserialize)]
pub struct PmListQuery {
    pub folder: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub label: Option<i64>,
    pub popover: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PmNewQuery {
    pub to: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct NewPmForm {
    pub _csrf: Option<String>,
    pub recipients: String,
    pub subject: String,
    pub body_raw: String,
    pub body_format: Option<String>,
    pub attachment_ids: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ReplyPmForm {
    pub _csrf: Option<String>,
    pub body_raw: String,
    pub body_format: Option<String>,
    pub attachment_ids: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ToggleFlagForm {
    pub _csrf: Option<String>,
    pub value: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AddParticipantForm {
    pub _csrf: Option<String>,
    pub username: String,
}

#[derive(Debug, Deserialize)]
pub struct ArchivePmForm {
    pub _csrf: Option<String>,
    pub archived: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CsrfOnlyForm {
    pub _csrf: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateLabelForm {
    pub _csrf: Option<String>,
    pub name: String,
    pub color: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ReportPmForm {
    pub _csrf: Option<String>,
    pub message_id: i64,
    pub reason: String,
}

fn render_pm_html(base_path: &str, body_raw: &str, format: BodyFormat) -> String {
    let ctx = RenderContext {
        base_path,
        ..RenderContext::default()
    };
    match format {
        BodyFormat::Markdown => render_markdown(body_raw, &ctx).html,
        BodyFormat::SmfBbcode => render_bbcode(body_raw, &ctx, &[]).html,
    }
}

pub async fn messages_list_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<PmListQuery>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.evaluator().can_global(Some(&sess.identity), "pm.use") {
        return Err(WebError::Forbidden(
            "Private messaging is disabled for your account.".to_string(),
        ));
    }

    let (folder, folder_name) = if let Some(lid) = q.label {
        (PmFolder::Label(lid), "label".to_string())
    } else {
        match q.folder.as_deref() {
            Some("sent") => (PmFolder::Sent, "sent".to_string()),
            Some("starred") => (PmFolder::Starred, "starred".to_string()),
            Some("archived") => (PmFolder::Archived, "archived".to_string()),
            _ => (PmFolder::Inbox, "inbox".to_string()),
        }
    };

    let is_popover = q.popover.as_deref() == Some("1");
    let limit = if is_popover { 8 } else { 50 };
    let (convs, labels) = tokio::try_join!(
        PmRepo::list_conversations(&state.pool, sess.user.user_id(), folder, limit, 0),
        PmRepo::list_labels(&state.pool, sess.user.user_id()),
    )?;

    let conv_vms: Vec<serde_json::Value> = convs
        .into_iter()
        .map(|c| {
            let (last_iso, last_label) = fmt_time(c.last_message_at);
            serde_json::json!({
                "id": c.id,
                "subject": c.subject,
                "url": state.urls.url_for(&format!("/messages/{}", c.id)),
                "message_count": c.message_count,
                "unread": c.unread,
                "is_archived": c.is_archived,
                "is_starred": c.is_starred,
                "is_pinned": c.is_pinned,
                "is_locked": c.is_locked,
                "last_sender_name": c.last_sender_name,
                "last_snippet": c.last_snippet,
                "last_message_iso": last_iso,
                "last_message_label": last_label,
                "participants": c.participant_names.join(", "),
            })
        })
        .collect();

    if is_popover {
        let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
        let tid = theme.id.clone();
        let html = state.themes.load().render(
            &tid,
            "partials/messages_popover.html",
            serde_json::json!({
                "conversations": conv_vms,
            }),
        )?;
        return Ok(Html(html).into_response());
    }

    let label_vms: Vec<serde_json::Value> = labels
        .into_iter()
        .map(|l| {
            serde_json::json!({
                "id": l.id,
                "name": l.name,
                "color": l.color,
                "url": state.urls.url_for(&format!("/messages?label={}", l.id)),
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/messages.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Private Messages".to_string() },
            "theme": theme,
            "page_title": "Messages",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "unread_badge": ctx.unread_badge,
            "folder": folder_name,
            "active_label_id": q.label,
            "conversations": conv_vms,
            "labels": label_vms,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn messages_new_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<PmNewQuery>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.evaluator().can_global(Some(&sess.identity), "pm.use") {
        return Err(WebError::Forbidden(
            "Private messaging is disabled for your account.".to_string(),
        ));
    }

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/message_new.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "New Private Message".to_string() },
            "theme": theme,
            "page_title": "New Private Message",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "unread_badge": ctx.unread_badge,
            "to": q.to.unwrap_or_default(),
            "allow_format_choice": ctx.settings.allow_format_choice,
            "default_post_format": sess.user.default_post_format,
            "error": serde_json::Value::Null,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn messages_new_post(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<NewPmForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.evaluator().can_global(Some(&sess.identity), "pm.use") {
        return Err(WebError::Forbidden(
            "Private messaging is disabled for your account.".to_string(),
        ));
    }

    let subject = form.subject.trim();
    let body_raw = form.body_raw.trim();
    if subject.is_empty() || body_raw.is_empty() {
        return Err(WebError::BadRequest(
            "Subject and message cannot be empty.".to_string(),
        ));
    }

    let mut recipient_ids = Vec::new();
    for raw_name in form.recipients.split(',') {
        let trimmed = raw_name.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(target) = UserRepo::find_by_username_ci(&state.pool, trimmed).await? else {
            let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
            let tid = theme.id.clone();
            let html = state.themes.load().render(
                &tid,
                "pages/message_new.html",
                serde_json::json!({
                    "site": SiteChrome { name: ctx.settings.site_name, tagline: "New Private Message".to_string() },
                    "theme": theme,
                    "page_title": "New Private Message",
                    "csp_nonce": nonce.0,
                    "csrf_token": sess.csrf_token,
                    "viewer_authenticated": true,
                    "viewer_is_admin": sess.identity.is_admin,
                    "unread_badge": ctx.unread_badge,
                    "to": form.recipients,
                    "allow_format_choice": ctx.settings.allow_format_choice,
                    "default_post_format": sess.user.default_post_format,
                    "error": format!("User '{trimmed}' not found."),
                }),
            )?;
            return Ok(Html(html).into_response());
        };
        if target.id != sess.user.id {
            recipient_ids.push(target.user_id());
        }
    }

    let format = match (
        ctx.settings.allow_format_choice,
        form.body_format.as_deref(),
    ) {
        (true, Some("smf_bbcode")) => BodyFormat::SmfBbcode,
        (true, Some("markdown")) => BodyFormat::Markdown,
        _ => ctx.settings.default_post_format,
    };
    let body_html = render_pm_html(&state.urls.base_path, body_raw, format);

    let (conv_id, msg_id, notify_users) = PmRepo::create_conversation(
        &state.pool,
        CreatePmInput {
            sender_id: sess.user.user_id(),
            sender_name_snapshot: &sess.user.display_name,
            recipient_ids: &recipient_ids,
            subject,
            body_raw,
            body_format: format,
            body_html_cache: &body_html,
            ip_addr: Some(IpNetwork::from(client_ip)),
        },
    )
    .await?;

    let att_ids = parse_pm_attachment_ids(form.attachment_ids.as_deref());
    let max_per = usize::try_from(ctx.settings.upload_max_per_post.max(1)).unwrap_or(10);
    if att_ids.len() > max_per {
        return Err(WebError::BadRequest(format!(
            "A message may include at most {max_per} attachments."
        )));
    }
    if !att_ids.is_empty() {
        MediaRepo::attach_drafts_to_pm_message(&state.pool, msg_id, sess.user.user_id(), &att_ids)
            .await?;
    }

    let recipient_i64: Vec<i64> = notify_users.iter().map(|u| u.0).collect();
    let pm_url = state.urls.url_for(&format!("/messages/{conv_id}"));
    // Best-effort in-app PM notification + live SSE push
    for uid in notify_users {
        let _ = sqlx::query(
            "INSERT INTO notifications (user_id, kind, actor_id, target_type, target_id, payload)
             VALUES ($1, 'pm_received', $2, 'pm_conversation', $3, $4)",
        )
        .bind(uid.0)
        .bind(sess.user.id)
        .bind(conv_id)
        .bind(serde_json::json!({
            "subject": subject,
            "actor_name": sess.user.display_name,
        }))
        .execute(&state.pool)
        .await;
        let _ = state.live_tx.send(LiveEvent::UserAlert {
            user_id: uid.0,
            kind: "pm".to_string(),
            title: format!("New PM from {}: {}", sess.user.display_name, subject),
            url: pm_url.clone(),
        });
    }
    let _ = state.live_tx.send(LiveEvent::PmMessage {
        conversation_id: conv_id,
        message_id: msg_id,
        sender_id: sess.user.id,
        sender_name: sess.user.display_name.clone(),
        recipient_ids: recipient_i64,
    });

    Ok(Redirect::to(&state.urls.url_for(&format!("/messages/{conv_id}"))).into_response())
}

pub async fn message_thread_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Path(conversation_id): Path<i64>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.evaluator().can_global(Some(&sess.identity), "pm.use") {
        return Err(WebError::Forbidden(
            "Private messaging is disabled for your account.".to_string(),
        ));
    }

    let Some(header) =
        PmRepo::get_conversation_for_user(&state.pool, conversation_id, sess.user.user_id())
            .await?
    else {
        return Err(WebError::NotFound("Conversation not found".to_string()));
    };

    let (messages, participants, all_labels, applied_label_ids) = tokio::try_join!(
        PmRepo::list_messages_for_user(&state.pool, conversation_id, sess.user.user_id()),
        PmRepo::list_participants(&state.pool, conversation_id),
        PmRepo::list_labels(&state.pool, sess.user.user_id()),
        PmRepo::list_conversation_label_ids(&state.pool, conversation_id, sess.user.user_id()),
    )?;

    let last_msg_id = messages.iter().map(|m| m.id).max().unwrap_or(0);
    if last_msg_id > header.last_read_pm_id {
        PmRepo::mark_conversation_read(
            &state.pool,
            conversation_id,
            sess.user.user_id(),
            last_msg_id,
        )
        .await?;
    }

    let applied_set: HashSet<i64> = applied_label_ids.into_iter().collect();
    let can_add_participant = sess.identity.is_admin
        || !sess.identity.effective_group_ids.iter().any(|gid| {
            ctx.snapshot
                .global_rules
                .get(&(*gid, "pm.add_participants".to_string()))
                == Some(&PermissionEffect::Deny)
        });

    let msg_ids: Vec<i64> = messages.iter().map(|m| m.id).collect();
    let pm_att_map = MediaRepo::list_attachments_for_pm_messages(&state.pool, &msg_ids)
        .await
        .unwrap_or_default();

    let msg_vms: Vec<serde_json::Value> = messages
        .into_iter()
        .map(|m| {
            let author_url = m.sender_id.map(|uid| {
                let slug = m
                    .sender_username
                    .as_deref()
                    .map_or_else(String::new, slugify);
                state.urls.url_for(&resource_path("users", uid, &slug))
            });
            let (created_iso, created_label) = fmt_time(m.created_at);
            let atts: Vec<serde_json::Value> = pm_att_map
                .get(&m.id)
                .map(|list| {
                    list.iter()
                        .map(|a| {
                            serde_json::json!({
                                "id": a.id,
                                "filename": a.filename,
                                "size_label": crate::forum_handlers::human_size(a.size_bytes),
                                "url": state.urls.url_for(&format!("/attachments/{}/{}", a.id, slugify(&a.filename))),
                                "is_image": crate::composer_handlers::is_safe_raster_mime(&a.mime_type),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            serde_json::json!({
                "id": m.id,
                "sender_name": m.sender_name_snapshot,
                "sender_url": author_url,
                "sender_group": m.sender_group_name,
                "sender_custom_title": m.sender_custom_title,
                "body_html": m.body_html_cache,
                "created_iso": created_iso,
                "created_label": created_label,
                "attachments": atts,
            })
        })
        .collect();

    let part_vms: Vec<serde_json::Value> = participants
        .into_iter()
        .filter(|p| !p.is_deleted)
        .map(|p| {
            serde_json::json!({
                "user_id": p.user_id,
                "username": p.username,
                "display_name": p.display_name,
                "url": state.urls.url_for(&resource_path("users", p.user_id, &slugify(&p.username))),
            })
        })
        .collect();

    let label_vms: Vec<serde_json::Value> = all_labels
        .into_iter()
        .map(|l| {
            serde_json::json!({
                "id": l.id,
                "name": l.name,
                "checked": applied_set.contains(&l.id),
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/message_thread.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Private Conversation".to_string() },
            "theme": theme,
            "page_title": header.subject,
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "unread_badge": ctx.unread_badge,
            "conversation": {
                "id": header.id,
                "subject": header.subject,
                "is_archived": header.is_archived,
                "is_starred": header.is_starred,
                "is_pinned": header.is_pinned,
                "is_locked": header.is_locked,
                "can_lock": header.created_by == Some(sess.user.id) || sess.identity.is_staff || sess.identity.is_admin,
                "last_msg_id": last_msg_id,
            },
            "messages": msg_vms,
            "participants": part_vms,
            "labels": label_vms,
            "can_add_participant": can_add_participant,
            "allow_format_choice": ctx.settings.allow_format_choice,
            "default_post_format": sess.user.default_post_format,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn message_reply_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
    axum::Form(form): axum::Form<ReplyPmForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.evaluator().can_global(Some(&sess.identity), "pm.use") {
        return Err(WebError::Forbidden(
            "Private messaging is disabled.".to_string(),
        ));
    }

    let body_raw = form.body_raw.trim();
    if body_raw.is_empty() {
        return Err(WebError::BadRequest(
            "Reply body cannot be empty.".to_string(),
        ));
    }
    let format = match (
        ctx.settings.allow_format_choice,
        form.body_format.as_deref(),
    ) {
        (true, Some("smf_bbcode")) => BodyFormat::SmfBbcode,
        (true, Some("markdown")) => BodyFormat::Markdown,
        _ => ctx.settings.default_post_format,
    };
    let body_html = render_pm_html(&state.urls.base_path, body_raw, format);

    let (msg_id, notify_users) = PmRepo::reply_conversation(
        &state.pool,
        ReplyPmInput {
            conversation_id,
            sender_id: sess.user.user_id(),
            sender_name_snapshot: &sess.user.display_name,
            body_raw,
            body_format: format,
            body_html_cache: &body_html,
            ip_addr: Some(IpNetwork::from(client_ip)),
        },
    )
    .await?;

    let att_ids = parse_pm_attachment_ids(form.attachment_ids.as_deref());
    let max_per = usize::try_from(ctx.settings.upload_max_per_post.max(1)).unwrap_or(10);
    if att_ids.len() > max_per {
        return Err(WebError::BadRequest(format!(
            "A message may include at most {max_per} attachments."
        )));
    }
    if !att_ids.is_empty() {
        MediaRepo::attach_drafts_to_pm_message(&state.pool, msg_id, sess.user.user_id(), &att_ids)
            .await?;
    }

    let recipient_i64: Vec<i64> = notify_users.iter().map(|u| u.0).collect();
    let pm_url = state.urls.url_for(&format!("/messages/{conversation_id}"));
    for uid in notify_users {
        let _ = sqlx::query(
            "INSERT INTO notifications (user_id, kind, actor_id, target_type, target_id, payload)
             VALUES ($1, 'pm_received', $2, 'pm_conversation', $3, $4)",
        )
        .bind(uid.0)
        .bind(sess.user.id)
        .bind(conversation_id)
        .bind(serde_json::json!({ "actor_name": sess.user.display_name }))
        .execute(&state.pool)
        .await;
        let _ = state.live_tx.send(LiveEvent::UserAlert {
            user_id: uid.0,
            kind: "pm".to_string(),
            title: format!("New PM reply from {}", sess.user.display_name),
            url: pm_url.clone(),
        });
    }
    let _ = state.live_tx.send(LiveEvent::PmMessage {
        conversation_id,
        message_id: msg_id,
        sender_id: sess.user.id,
        sender_name: sess.user.display_name.clone(),
        recipient_ids: recipient_i64,
    });

    Ok(Redirect::to(&state.urls.url_for(&format!("/messages/{conversation_id}"))).into_response())
}

pub async fn message_add_participant_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
    axum::Form(form): axum::Form<AddParticipantForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.evaluator().can_global(Some(&sess.identity), "pm.use") {
        return Err(WebError::Forbidden(
            "Private messaging is disabled.".to_string(),
        ));
    }
    let denied = !sess.identity.is_admin
        && sess.identity.effective_group_ids.iter().any(|gid| {
            ctx.snapshot
                .global_rules
                .get(&(*gid, "pm.add_participants".to_string()))
                == Some(&PermissionEffect::Deny)
        });
    if denied {
        return Err(WebError::Forbidden(
            "Cannot add participants to PMs.".to_string(),
        ));
    }

    let Some(target) = UserRepo::find_by_username_ci(&state.pool, &form.username).await? else {
        return Err(WebError::NotFound("Target user not found.".to_string()));
    };
    PmRepo::add_participant(
        &state.pool,
        conversation_id,
        sess.user.user_id(),
        target.user_id(),
    )
    .await?;

    Ok(Redirect::to(&state.urls.url_for(&format!("/messages/{conversation_id}"))).into_response())
}

pub async fn message_archive_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
    axum::Form(form): axum::Form<ArchivePmForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let archived = form
        .archived
        .as_deref()
        .is_none_or(|v| v != "0" && v != "false");
    PmRepo::set_archived(&state.pool, conversation_id, sess.user.user_id(), archived).await?;
    Ok(Redirect::to(&state.urls.url_for(&format!("/messages/{conversation_id}"))).into_response())
}

pub async fn message_leave_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    PmRepo::leave_conversation(&state.pool, conversation_id, sess.user.user_id()).await?;
    Ok(Redirect::to(&state.urls.url_for("/messages")).into_response())
}

pub async fn message_star_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
    axum::Form(form): axum::Form<ToggleFlagForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let val = form
        .value
        .as_deref()
        .is_none_or(|v| v != "0" && v != "false");
    PmRepo::set_starred(&state.pool, conversation_id, sess.user.user_id(), val).await?;
    Ok(Redirect::to(&state.urls.url_for(&format!("/messages/{conversation_id}"))).into_response())
}

pub async fn message_pin_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
    axum::Form(form): axum::Form<ToggleFlagForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let val = form
        .value
        .as_deref()
        .is_none_or(|v| v != "0" && v != "false");
    PmRepo::set_pinned(&state.pool, conversation_id, sess.user.user_id(), val).await?;
    Ok(Redirect::to(&state.urls.url_for(&format!("/messages/{conversation_id}"))).into_response())
}

pub async fn message_lock_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
    axum::Form(form): axum::Form<ToggleFlagForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let Some(header) =
        PmRepo::get_conversation_for_user(&state.pool, conversation_id, sess.user.user_id())
            .await?
    else {
        return Err(WebError::NotFound("Conversation not found".to_string()));
    };
    if header.created_by != Some(sess.user.id) && !sess.identity.is_staff && !sess.identity.is_admin
    {
        return Err(WebError::Forbidden(
            "Only the conversation starter or staff can lock this conversation.".to_string(),
        ));
    }
    let val = form
        .value
        .as_deref()
        .is_none_or(|v| v != "0" && v != "false");
    PmRepo::set_locked(&state.pool, conversation_id, val).await?;
    Ok(Redirect::to(&state.urls.url_for(&format!("/messages/{conversation_id}"))).into_response())
}

fn parse_pm_attachment_ids(raw: Option<&str>) -> Vec<AttachmentId> {
    raw.unwrap_or("")
        .split(',')
        .filter_map(|p| p.trim().parse::<i64>().ok())
        .map(AttachmentId)
        .collect()
}

pub async fn pm_label_create_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<CreateLabelForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    PmRepo::create_label(
        &state.pool,
        sess.user.user_id(),
        &form.name,
        form.color.as_deref(),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/messages")).into_response())
}

pub async fn message_labels_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
    body: axum::body::Bytes,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    let mut csrf: Option<String> = None;
    let mut label_ids: Vec<i64> = Vec::new();
    for (k, v) in url::form_urlencoded::parse(&body) {
        if k == "_csrf" {
            csrf = Some(v.into_owned());
        } else if k == "label_id"
            && let Ok(id) = v.parse::<i64>()
        {
            label_ids.push(id);
        }
    }
    verify_csrf(&state, &headers, sess, csrf.as_deref())?;
    PmRepo::set_conversation_labels(
        &state.pool,
        conversation_id,
        sess.user.user_id(),
        &label_ids,
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for(&format!("/messages/{conversation_id}"))).into_response())
}

pub async fn message_report_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(conversation_id): Path<i64>,
    axum::Form(form): axum::Form<ReportPmForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let Some(msg) =
        PmRepo::get_message_for_participant(&state.pool, form.message_id, sess.user.user_id())
            .await?
    else {
        return Err(WebError::NotFound("Message not found".to_string()));
    };
    if msg.conversation_id != conversation_id {
        return Err(WebError::NotFound("Message not found".to_string()));
    }
    let reason = form.reason.trim();
    if reason.is_empty() {
        return Err(WebError::BadRequest(
            "Report reason is required.".to_string(),
        ));
    }
    sqlx::query(
        "INSERT INTO reports (target_type, target_id, board_id, reporter_id, reason)
         VALUES ('pm_message', $1, NULL, $2, $3)",
    )
    .bind(msg.id)
    .bind(sess.user.id)
    .bind(reason)
    .execute(&state.pool)
    .await
    .map_err(bw_db::error::DbError::from)?;

    let _ = state.live_tx.send(LiveEvent::ModQueueUpdate {
        delta: 1,
        kind: "pm_report".to_string(),
    });

    Ok(Redirect::to(&state.urls.url_for(&format!("/messages/{conversation_id}"))).into_response())
}
