//! Complete Moderation Suite HTTP handlers (`/mod/*`, inline topic/post actions, reports, warnings, bans, audit log).

use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Redirect, Response};
use bw_core::types::{BoardId, PostId, TopicId, UserId};
use bw_db::forum::ForumRepo;
use bw_db::moderation::{AuditRepo, ModRepo};
use bw_db::pm::PmRepo;
use bw_db::social::NotificationRepo;
use bw_db::users::UserRepo;
use chrono::{Duration, Utc};
use serde::Deserialize;
use sqlx::types::ipnetwork::IpNetwork;

use crate::auth_middleware::{AuthContext, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::error::WebError;
use crate::forum_handlers::{
    SiteChrome, ViewerContext, fmt_time, load_viewer_context, resolve_page_theme, resource_path,
};
use crate::security_headers::CspNonce;
use crate::state::{AppState, LiveEvent};
use crate::url::slugify;

#[derive(Debug, Deserialize)]
pub struct CsrfOnlyForm {
    pub _csrf: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DeleteReasonForm {
    pub _csrf: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ReplyBanForm {
    pub _csrf: Option<String>,
    pub action: Option<String>,
    pub username: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub user_id: Option<i64>,
    pub reason: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub days: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct ReportPostForm {
    pub _csrf: Option<String>,
    pub reason: String,
}

#[derive(Debug, Deserialize)]
pub struct ReportFilterQuery {
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ReportCommentForm {
    pub _csrf: Option<String>,
    pub body: String,
}

#[derive(Debug, Deserialize)]
pub struct ReportStatusForm {
    pub _csrf: Option<String>,
    pub status: String,
}

#[derive(Debug, Deserialize)]
pub struct WarningForm {
    pub _csrf: Option<String>,
    pub username: String,
    pub points: i16,
    pub reason: String,
    pub staff_notes: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub post_id: Option<i64>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub expires_days: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct BanForm {
    pub _csrf: Option<String>,
    pub scope: String,
    pub username: Option<String>,
    pub email_pattern: Option<String>,
    pub ip_cidr: Option<String>,
    pub reason: String,
    pub staff_notes: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub expires_days: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    pub action: Option<String>,
    pub target_type: Option<String>,
}

fn has_any_mod_access(ctx: &ViewerContext, auth: &AuthContext) -> bool {
    let Some(ref sess) = auth.session else {
        return false;
    };
    sess.identity.is_admin
        || sess.identity.is_staff
        || !sess.identity.moderated_boards.is_empty()
        || ctx
            .evaluator()
            .can_global(Some(&sess.identity), "mod.access")
}

pub async fn mod_dashboard_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    if !has_any_mod_access(&ctx, &auth) {
        return Err(WebError::Forbidden(
            "Moderator access required.".to_string(),
        ));
    }

    let (counts, recent_audit) = tokio::try_join!(
        ModRepo::dashboard_counts(&state.pool),
        AuditRepo::list(&state.pool, None, None, 15, 0),
    )?;

    let audit_vms: Vec<serde_json::Value> = recent_audit
        .into_iter()
        .map(|a| {
            serde_json::json!({
                "actor": a.actor_name_snapshot,
                "action": a.action,
                "target_type": a.target_type,
                "target_id": a.target_id,
                "created_label": fmt_time(a.created_at).1,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/mod_dashboard.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Moderation Center".to_string() },
            "theme": theme,
            "page_title": "Moderation Dashboard",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "counts": {
                "unapproved_topics": counts.unapproved_topics,
                "unapproved_posts": counts.unapproved_posts,
                "pending_users": counts.pending_users,
                "open_reports": counts.open_reports,
                "active_bans": counts.active_bans,
            },
            "recent_audit": audit_vms,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn mod_approval_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    if !has_any_mod_access(&ctx, &auth) {
        return Err(WebError::Forbidden(
            "Moderator access required.".to_string(),
        ));
    }
    let eval = ctx.evaluator();

    let (topics, posts, users) = tokio::try_join!(
        ModRepo::list_unapproved_topics(&state.pool),
        ModRepo::list_unapproved_posts(&state.pool),
        ModRepo::list_pending_users(&state.pool),
    )?;

    let topic_vms: Vec<serde_json::Value> = topics
        .into_iter()
        .filter(|t| {
            eval.can_board(
                Some(&sess.identity),
                "mod.approve_posts",
                BoardId(t.board_id),
            )
        })
        .map(|t| {
            serde_json::json!({
                "id": t.id,
                "title": t.title,
                "board_name": t.board_name,
                "author_name": t.author_name_snapshot,
                "created_label": fmt_time(t.created_at).1,
            })
        })
        .collect();

    let post_vms: Vec<serde_json::Value> = posts
        .into_iter()
        .filter(|p| {
            eval.can_board(
                Some(&sess.identity),
                "mod.approve_posts",
                BoardId(p.board_id),
            )
        })
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "topic_title": p.topic_title,
                "board_name": p.board_name,
                "author_name": p.author_name_snapshot,
                "excerpt": p.body_raw.chars().take(200).collect::<String>(),
                "created_label": fmt_time(p.created_at).1,
            })
        })
        .collect();

    let user_vms: Vec<serde_json::Value> = if sess.identity.is_staff || sess.identity.is_admin {
        users
            .into_iter()
            .map(|u| {
                serde_json::json!({
                    "id": u.id,
                    "username": u.username,
                    "display_name": u.display_name,
                    "email": u.email,
                    "created_label": fmt_time(u.created_at).1,
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/mod_approval.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Approval Queue".to_string() },
            "theme": theme,
            "page_title": "Approval Queue",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "topics": topic_vms,
            "posts": post_vms,
            "users": user_vms,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn mod_approval_user_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path((user_id, decision)): Path<(i64, String)>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    if !sess.identity.is_staff && !sess.identity.is_admin {
        return Err(WebError::Forbidden("Staff access required.".to_string()));
    }
    let next_status = match decision.as_str() {
        "approve" => bw_core::types::AccountStatus::Active,
        "reject" => bw_core::types::AccountStatus::Deactivated,
        _ => {
            return Err(WebError::BadRequest(
                "Invalid user approval action".to_string(),
            ));
        }
    };
    UserRepo::update_status(&state.pool, UserId(user_id), next_status).await?;
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        &format!("user.{decision}"),
        "user",
        Some(user_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({}),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/mod/approval")).into_response())
}

pub async fn mod_topic_action_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path((topic_id, action)): Path<(i64, String)>,
    body: Bytes,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };

    let mut csrf: Option<String> = None;
    let mut dest_board_id: Option<i64> = None;
    let mut target_topic_id: Option<i64> = None;
    let mut new_title: Option<String> = None;
    let mut reason = String::new();
    let mut post_ids: Vec<i64> = Vec::new();
    for (k, v) in url::form_urlencoded::parse(&body) {
        match k.as_ref() {
            "_csrf" => csrf = Some(v.into_owned()),
            "dest_board_id" => dest_board_id = v.parse::<i64>().ok(),
            "target_topic_id" => target_topic_id = v.parse::<i64>().ok(),
            "new_title" => new_title = Some(v.into_owned()),
            "reason" => reason = v.into_owned(),
            "post_id" => {
                if let Ok(pid) = v.parse::<i64>() {
                    post_ids.push(pid);
                }
            }
            "post_ids" => {
                for part in v.split(',') {
                    if let Ok(pid) = part.trim().parse::<i64>() {
                        post_ids.push(pid);
                    }
                }
            }
            _ => {}
        }
    }
    verify_csrf(&state, &headers, sess, csrf.as_deref())?;

    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let tid = TopicId(topic_id);
    let Some(topic) = ForumRepo::get_topic(&state.pool, tid).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    let bid = BoardId(topic.board_id);
    let ip = Some(IpNetwork::from(client_ip));

    match action.as_str() {
        "lock" | "unlock" => {
            let can_lock = eval.can_board(Some(&sess.identity), "mod.lock_any", bid)
                || (topic.author_id == Some(sess.user.id)
                    && eval.can_board(Some(&sess.identity), "topic.lock_own", bid));
            if !can_lock {
                return Err(WebError::Forbidden(
                    "Cannot lock/unlock this topic.".to_string(),
                ));
            }
            let locked = action == "lock";
            ModRepo::set_topic_locked(&state.pool, tid, locked).await?;
            let _ = state.live_tx.send(LiveEvent::TopicLockChanged {
                topic_id,
                board_id: topic.board_id,
                is_locked: locked,
                actor_id: Some(sess.user.id),
            });
            AuditRepo::record(
                &state.pool,
                Some(sess.user.user_id()),
                &sess.user.display_name,
                &format!("topic.{action}"),
                "topic",
                Some(topic_id),
                ip,
                serde_json::json!({}),
            )
            .await?;
            Ok(Redirect::to(
                &state
                    .urls
                    .url_for(&resource_path("topics", topic.id, &topic.slug)),
            )
            .into_response())
        }
        "sticky" | "unsticky" => {
            if !eval.can_board(Some(&sess.identity), "mod.sticky", bid) {
                return Err(WebError::Forbidden(
                    "Cannot sticky/unsticky this topic.".to_string(),
                ));
            }
            ModRepo::set_topic_sticky(&state.pool, tid, action == "sticky").await?;
            AuditRepo::record(
                &state.pool,
                Some(sess.user.user_id()),
                &sess.user.display_name,
                &format!("topic.{action}"),
                "topic",
                Some(topic_id),
                ip,
                serde_json::json!({}),
            )
            .await?;
            Ok(Redirect::to(
                &state
                    .urls
                    .url_for(&resource_path("topics", topic.id, &topic.slug)),
            )
            .into_response())
        }
        "move" => {
            if !eval.can_board(Some(&sess.identity), "mod.move", bid) {
                return Err(WebError::Forbidden("Cannot move this topic.".to_string()));
            }
            let dest_bid = dest_board_id
                .ok_or_else(|| WebError::BadRequest("Destination board required.".to_string()))?;
            if !eval.can_board(Some(&sess.identity), "board.view", BoardId(dest_bid)) {
                return Err(WebError::Forbidden(
                    "No access to destination board.".to_string(),
                ));
            }
            ModRepo::move_topic(&state.pool, tid, BoardId(dest_bid)).await?;
            AuditRepo::record(
                &state.pool,
                Some(sess.user.user_id()),
                &sess.user.display_name,
                "topic.move",
                "topic",
                Some(topic_id),
                ip,
                serde_json::json!({ "from_board_id": bid.0, "to_board_id": dest_bid }),
            )
            .await?;
            Ok(Redirect::to(
                &state
                    .urls
                    .url_for(&resource_path("topics", topic.id, &topic.slug)),
            )
            .into_response())
        }
        "split" => {
            if !eval.can_board(Some(&sess.identity), "mod.split_merge", bid) {
                return Err(WebError::Forbidden("Cannot split this topic.".to_string()));
            }
            let dest_bid = dest_board_id.unwrap_or(topic.board_id);
            let title = new_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    WebError::BadRequest("New topic title required for split.".to_string())
                })?;
            let slug = slugify(title);
            let new_tid =
                ModRepo::split_topic(&state.pool, tid, &post_ids, BoardId(dest_bid), title, &slug)
                    .await?;
            AuditRepo::record(
                &state.pool,
                Some(sess.user.user_id()),
                &sess.user.display_name,
                "topic.split",
                "topic",
                Some(new_tid.0),
                ip,
                serde_json::json!({ "source_topic_id": topic_id, "post_ids": post_ids }),
            )
            .await?;
            Ok(Redirect::to(
                &state
                    .urls
                    .url_for(&resource_path("topics", new_tid.0, &slug)),
            )
            .into_response())
        }
        "merge" => {
            if !eval.can_board(Some(&sess.identity), "mod.split_merge", bid) {
                return Err(WebError::Forbidden("Cannot merge this topic.".to_string()));
            }
            let dst_tid = target_topic_id.ok_or_else(|| {
                WebError::BadRequest("Target topic ID required for merge.".to_string())
            })?;
            let Some(dst_topic) = ForumRepo::get_topic(&state.pool, TopicId(dst_tid)).await? else {
                return Err(WebError::NotFound("Target topic not found".to_string()));
            };
            if !eval.can_board(
                Some(&sess.identity),
                "board.view",
                BoardId(dst_topic.board_id),
            ) {
                return Err(WebError::Forbidden(
                    "Cannot access target topic board.".to_string(),
                ));
            }
            ModRepo::merge_topics(&state.pool, tid, TopicId(dst_tid)).await?;
            AuditRepo::record(
                &state.pool,
                Some(sess.user.user_id()),
                &sess.user.display_name,
                "topic.merge",
                "topic",
                Some(dst_tid),
                ip,
                serde_json::json!({ "source_topic_id": topic_id }),
            )
            .await?;
            Ok(Redirect::to(&state.urls.url_for(&resource_path(
                "topics",
                dst_topic.id,
                &dst_topic.slug,
            )))
            .into_response())
        }
        "delete" => {
            if !eval.can_board(Some(&sess.identity), "mod.delete_any", bid) {
                return Err(WebError::Forbidden("Cannot delete this topic.".to_string()));
            }
            let moved_bin = ModRepo::soft_delete_topic(
                &state.pool,
                tid,
                sess.user.user_id(),
                reason.trim(),
                ctx.settings.deletion_mode.clone(),
            )
            .await?;
            AuditRepo::record(
                &state.pool,
                Some(sess.user.user_id()),
                &sess.user.display_name,
                "topic.delete",
                "topic",
                Some(topic_id),
                ip,
                serde_json::json!({ "reason": reason.trim(), "recycle_bin_id": moved_bin.map(|b| b.0) }),
            )
            .await?;
            Ok(Redirect::to(&state.urls.url_for(&format!("/boards/{}", bid.0))).into_response())
        }
        "restore" => {
            if !eval.can_board(Some(&sess.identity), "mod.delete_any", bid) {
                return Err(WebError::Forbidden(
                    "Cannot restore this topic.".to_string(),
                ));
            }
            ModRepo::restore_topic(&state.pool, tid).await?;
            AuditRepo::record(
                &state.pool,
                Some(sess.user.user_id()),
                &sess.user.display_name,
                "topic.restore",
                "topic",
                Some(topic_id),
                ip,
                serde_json::json!({}),
            )
            .await?;
            Ok(Redirect::to(
                &state
                    .urls
                    .url_for(&resource_path("topics", topic.id, &topic.slug)),
            )
            .into_response())
        }
        "purge" => {
            if !sess.identity.is_admin {
                return Err(WebError::Forbidden(
                    "Admin permission required for hard purge.".to_string(),
                ));
            }
            ModRepo::hard_purge_topic(&state.pool, tid).await?;
            AuditRepo::record(
                &state.pool,
                Some(sess.user.user_id()),
                &sess.user.display_name,
                "topic.purge",
                "topic",
                Some(topic_id),
                ip,
                serde_json::json!({ "title": topic.title }),
            )
            .await?;
            Ok(Redirect::to(&state.urls.url_for(&format!("/boards/{}", bid.0))).into_response())
        }
        "approve" => {
            if !eval.can_board(Some(&sess.identity), "mod.approve_posts", bid) {
                return Err(WebError::Forbidden(
                    "Cannot approve this topic.".to_string(),
                ));
            }
            ModRepo::approve_topic(&state.pool, tid).await?;
            AuditRepo::record(
                &state.pool,
                Some(sess.user.user_id()),
                &sess.user.display_name,
                "topic.approve",
                "topic",
                Some(topic_id),
                ip,
                serde_json::json!({}),
            )
            .await?;
            Ok(Redirect::to(&state.urls.url_for("/mod/approval")).into_response())
        }
        _ => Err(WebError::BadRequest(
            "Unknown topic moderation action".to_string(),
        )),
    }
}

pub async fn mod_topic_reply_ban_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(topic_id): Path<i64>,
    axum::Form(form): axum::Form<ReplyBanForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    let tid = TopicId(topic_id);
    let Some(topic) = ForumRepo::get_topic(&state.pool, tid).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    if !ctx.evaluator().can_board(
        Some(&sess.identity),
        "mod.reply_ban",
        BoardId(topic.board_id),
    ) {
        return Err(WebError::Forbidden(
            "Cannot manage topic reply bans.".to_string(),
        ));
    }

    if form.action.as_deref() == Some("remove")
        && let Some(uid) = form.user_id
    {
        ModRepo::remove_topic_reply_ban(&state.pool, tid, UserId(uid)).await?;
        AuditRepo::record(
            &state.pool,
            Some(sess.user.user_id()),
            &sess.user.display_name,
            "topic.reply_ban.remove",
            "topic",
            Some(topic_id),
            Some(IpNetwork::from(client_ip)),
            serde_json::json!({ "target_user_id": uid }),
        )
        .await?;
    } else if let Some(uname) = form
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some(target) = UserRepo::find_by_username_ci(&state.pool, uname).await? else {
            return Err(WebError::NotFound("Target user not found".to_string()));
        };
        let exp = form
            .days
            .filter(|&d| d > 0)
            .map(|d| Utc::now() + Duration::days(d.min(3650)));
        let reason = form.reason.as_deref().unwrap_or("Restricted by moderator");
        ModRepo::add_topic_reply_ban(
            &state.pool,
            tid,
            target.user_id(),
            sess.user.user_id(),
            reason,
            exp,
        )
        .await?;
        AuditRepo::record(
            &state.pool,
            Some(sess.user.user_id()),
            &sess.user.display_name,
            "topic.reply_ban.add",
            "topic",
            Some(topic_id),
            Some(IpNetwork::from(client_ip)),
            serde_json::json!({ "target_user_id": target.id, "reason": reason }),
        )
        .await?;
    }

    Ok(Redirect::to(
        &state
            .urls
            .url_for(&resource_path("topics", topic.id, &topic.slug)),
    )
    .into_response())
}

pub async fn mod_post_action_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path((post_id, action)): Path<(i64, String)>,
    axum::Form(form): axum::Form<DeleteReasonForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let pid = PostId(post_id);
    let Some(post) = ForumRepo::get_post(&state.pool, pid).await? else {
        return Err(WebError::NotFound("Post not found".to_string()));
    };
    let bid = BoardId(post.board_id);
    let ip = Some(IpNetwork::from(client_ip));
    let reason = form.reason.as_deref().map(str::trim).unwrap_or("");

    match action.as_str() {
        "delete" => {
            let can_del = eval.can_board(Some(&sess.identity), "mod.delete_any", bid)
                || (post.author_id == Some(sess.user.id)
                    && eval.can_board(Some(&sess.identity), "post.delete_own", bid));
            if !can_del {
                return Err(WebError::Forbidden("Cannot delete this post.".to_string()));
            }
            ModRepo::soft_delete_post(&state.pool, pid, sess.user.user_id(), reason).await?;
            let _ = state.live_tx.send(LiveEvent::PostDeleted {
                topic_id: post.topic_id,
                board_id: post.board_id,
                post_id,
                actor_id: Some(sess.user.id),
                is_deleted: true,
            });
            AuditRepo::record(
                &state.pool,
                Some(sess.user.user_id()),
                &sess.user.display_name,
                "post.delete",
                "post",
                Some(post_id),
                ip,
                serde_json::json!({ "reason": reason }),
            )
            .await?;
            Ok(
                Redirect::to(&state.urls.url_for(&format!("/topics/{}", post.topic_id)))
                    .into_response(),
            )
        }
        "restore" => {
            if !eval.can_board(Some(&sess.identity), "mod.delete_any", bid) {
                return Err(WebError::Forbidden("Cannot restore this post.".to_string()));
            }
            ModRepo::restore_post(&state.pool, pid).await?;
            let _ = state.live_tx.send(LiveEvent::PostDeleted {
                topic_id: post.topic_id,
                board_id: post.board_id,
                post_id,
                actor_id: Some(sess.user.id),
                is_deleted: false,
            });
            AuditRepo::record(
                &state.pool,
                Some(sess.user.user_id()),
                &sess.user.display_name,
                "post.restore",
                "post",
                Some(post_id),
                ip,
                serde_json::json!({}),
            )
            .await?;
            Ok(Redirect::to(&state.urls.url_for(&format!("/posts/{post_id}"))).into_response())
        }
        "approve" => {
            if !eval.can_board(Some(&sess.identity), "mod.approve_posts", bid) {
                return Err(WebError::Forbidden("Cannot approve this post.".to_string()));
            }
            ModRepo::approve_post(&state.pool, pid).await?;
            AuditRepo::record(
                &state.pool,
                Some(sess.user.user_id()),
                &sess.user.display_name,
                "post.approve",
                "post",
                Some(post_id),
                ip,
                serde_json::json!({}),
            )
            .await?;
            Ok(Redirect::to(&state.urls.url_for("/mod/approval")).into_response())
        }
        "purge" => {
            if !sess.identity.is_admin {
                return Err(WebError::Forbidden(
                    "Admin permission required to purge post.".to_string(),
                ));
            }
            ModRepo::hard_purge_post(&state.pool, pid).await?;
            AuditRepo::record(
                &state.pool,
                Some(sess.user.user_id()),
                &sess.user.display_name,
                "post.purge",
                "post",
                Some(post_id),
                ip,
                serde_json::json!({}),
            )
            .await?;
            Ok(
                Redirect::to(&state.urls.url_for(&format!("/topics/{}", post.topic_id)))
                    .into_response(),
            )
        }
        _ => Err(WebError::BadRequest("Unknown post action".to_string())),
    }
}

pub async fn post_report_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(post_id): Path<i64>,
    axum::Form(form): axum::Form<ReportPostForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let Some(post) = ForumRepo::get_post(&state.pool, PostId(post_id)).await? else {
        return Err(WebError::NotFound("Post not found".to_string()));
    };
    let bid = BoardId(post.board_id);
    if !eval.can_board(Some(&sess.identity), "board.view", bid) {
        return Err(WebError::NotFound("Post not found".to_string()));
    }
    if !eval.can_board(Some(&sess.identity), "post.report", bid) {
        return Err(WebError::Forbidden(
            "You cannot report posts here.".to_string(),
        ));
    }
    ModRepo::create_report(
        &state.pool,
        "post",
        post.id,
        Some(bid),
        sess.user.user_id(),
        &form.reason,
    )
    .await?;
    let _ = state.live_tx.send(LiveEvent::ModQueueUpdate {
        delta: 1,
        kind: "post_report".to_string(),
    });
    Ok(Redirect::to(&state.urls.url_for(&format!("/posts/{post_id}"))).into_response())
}

pub async fn mod_reports_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<ReportFilterQuery>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    if !has_any_mod_access(&ctx, &auth) {
        return Err(WebError::Forbidden(
            "Moderator access required.".to_string(),
        ));
    }
    let eval = ctx.evaluator();
    let rows = ModRepo::list_reports(&state.pool, q.status.as_deref()).await?;

    let report_vms: Vec<serde_json::Value> = rows
        .into_iter()
        .filter(|r| {
            r.board_id
                .is_none_or(|bid| eval.can_board(Some(&sess.identity), "board.view", BoardId(bid)))
        })
        .map(|r| {
            serde_json::json!({
                "id": r.id,
                "target_type": r.target_type,
                "target_id": r.target_id,
                "reporter_name": r.reporter_name.unwrap_or_else(|| "Unknown".to_string()),
                "reason": r.reason,
                "status": r.status,
                "url": state.urls.url_for(&format!("/mod/reports/{}", r.id)),
                "created_label": fmt_time(r.created_at).1,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/mod_reports.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Reports Queue".to_string() },
            "theme": theme,
            "page_title": "Reports Queue",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "status_filter": q.status.unwrap_or_default(),
            "reports": report_vms,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn mod_report_detail_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Path(report_id): Path<i64>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    if !has_any_mod_access(&ctx, &auth) {
        return Err(WebError::Forbidden(
            "Moderator access required.".to_string(),
        ));
    }
    let Some(report) = ModRepo::get_report(&state.pool, report_id).await? else {
        return Err(WebError::NotFound("Report not found".to_string()));
    };
    if let Some(bid) = report.board_id
        && !ctx
            .evaluator()
            .can_board(Some(&sess.identity), "board.view", BoardId(bid))
    {
        return Err(WebError::Forbidden(
            "Access denied for this board.".to_string(),
        ));
    }

    let target_excerpt = if report.target_type == "post" {
        ForumRepo::get_post(&state.pool, PostId(report.target_id))
            .await?
            .map(|p| {
                format!(
                    "Post #{} by {}: {}",
                    p.id, p.author_name_snapshot, p.body_raw
                )
            })
            .unwrap_or_else(|| "Post unavailable".to_string())
    } else {
        let msg: Option<(i64, String, String)> = sqlx::query_as(
            "SELECT id, sender_name_snapshot, body_raw FROM pm_messages WHERE id = $1",
        )
        .bind(report.target_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(bw_db::error::DbError::from)?;
        msg.map_or_else(
            || "PM message unavailable".to_string(),
            |(id, sender, body)| format!("PM #{id} from {sender}: {body}"),
        )
    };
    let _ = PmRepo::unread_pm_count;

    let comments = ModRepo::list_report_comments(&state.pool, report_id).await?;
    let comment_vms: Vec<serde_json::Value> = comments
        .into_iter()
        .map(|c| {
            serde_json::json!({
                "author_name": c.author_name.unwrap_or_else(|| "Staff".to_string()),
                "body": c.body,
                "created_label": fmt_time(c.created_at).1,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/mod_report_detail.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Report Detail".to_string() },
            "theme": theme,
            "page_title": format!("Report #{report_id}"),
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "report": {
                "id": report.id,
                "target_type": report.target_type,
                "target_id": report.target_id,
                "reporter_name": report.reporter_name.unwrap_or_else(|| "Unknown".to_string()),
                "reason": report.reason,
                "status": report.status,
                "target_excerpt": target_excerpt,
                "created_label": fmt_time(report.created_at).1,
            },
            "comments": comment_vms,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn mod_report_comment_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(report_id): Path<i64>,
    axum::Form(form): axum::Form<ReportCommentForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    if !has_any_mod_access(&ctx, &auth) {
        return Err(WebError::Forbidden(
            "Moderator access required.".to_string(),
        ));
    }
    ModRepo::add_report_comment(&state.pool, report_id, sess.user.user_id(), &form.body).await?;
    Ok(Redirect::to(&state.urls.url_for(&format!("/mod/reports/{report_id}"))).into_response())
}

pub async fn mod_report_status_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(report_id): Path<i64>,
    axum::Form(form): axum::Form<ReportStatusForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    if !has_any_mod_access(&ctx, &auth) {
        return Err(WebError::Forbidden(
            "Moderator access required.".to_string(),
        ));
    }
    ModRepo::resolve_report(&state.pool, report_id, &form.status, sess.user.user_id()).await?;
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "report.status",
        "report",
        Some(report_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "status": form.status }),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for(&format!("/mod/reports/{report_id}"))).into_response())
}

pub async fn mod_warnings_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    if !has_any_mod_access(&ctx, &auth) {
        return Err(WebError::Forbidden(
            "Moderator access required.".to_string(),
        ));
    }
    let rows = ModRepo::list_warnings(&state.pool, 50).await?;
    let vms: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|w| {
            serde_json::json!({
                "id": w.id,
                "username": w.username,
                "display_name": w.display_name,
                "issuer_name": w.issuer_name.unwrap_or_else(|| "System".to_string()),
                "points": w.points,
                "reason": w.reason,
                "created_label": fmt_time(w.created_at).1,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/mod_warnings.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "User Warnings".to_string() },
            "theme": theme,
            "page_title": "User Warnings",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "warnings": vms,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn mod_warnings_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<WarningForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    if !sess.identity.is_admin
        && !sess.identity.is_staff
        && !ctx
            .evaluator()
            .can_global(Some(&sess.identity), "mod.issue_warnings")
    {
        return Err(WebError::Forbidden("Cannot issue warnings.".to_string()));
    }
    let Some(target) = UserRepo::find_by_username_ci(&state.pool, &form.username).await? else {
        return Err(WebError::NotFound("Target user not found".to_string()));
    };
    let expires_at = form
        .expires_days
        .filter(|&d| d > 0)
        .map(|d| Utc::now() + Duration::days(d.min(3650)));
    let wid = ModRepo::issue_warning(
        &state.pool,
        target.user_id(),
        sess.user.user_id(),
        form.post_id.map(PostId),
        form.points,
        &form.reason,
        form.staff_notes.as_deref().unwrap_or(""),
        expires_at,
    )
    .await?;
    let _ = NotificationRepo::create_notification(
        &state.pool,
        target.user_id(),
        "warning_issued",
        Some(sess.user.user_id()),
        "warning",
        wid,
        serde_json::json!({ "points": form.points, "reason": form.reason }),
    )
    .await;
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "warning.issue",
        "user",
        Some(target.id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "warning_id": wid, "points": form.points, "reason": form.reason }),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/mod/warnings")).into_response())
}

pub async fn mod_bans_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    if !sess.identity.is_admin
        && !sess.identity.is_staff
        && !ctx
            .evaluator()
            .can_global(Some(&sess.identity), "mod.manage_bans")
    {
        return Err(WebError::Forbidden("Cannot manage bans.".to_string()));
    }
    let rows = ModRepo::list_bans(&state.pool).await?;
    let vms: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|b| {
            serde_json::json!({
                "ban_id": b.ban_id,
                "scope": b.scope,
                "reason": b.reason,
                "rule_type": b.rule_type,
                "target_username": b.target_username,
                "email_pattern": b.email_pattern,
                "ip_cidr": b.ip_cidr.map(|c| c.to_string()),
                "expires_label": b.expires_at.map(|ts| fmt_time(ts).1),
                "created_label": fmt_time(b.created_at).1,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/mod_bans.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Bans".to_string() },
            "theme": theme,
            "page_title": "Manage Bans",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "bans": vms,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn mod_bans_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<BanForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    if !sess.identity.is_admin
        && !ctx
            .evaluator()
            .can_global(Some(&sess.identity), "mod.manage_bans")
    {
        return Err(WebError::Forbidden("Cannot manage bans.".to_string()));
    }

    let target_uid = if let Some(uname) = form
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some(u) = UserRepo::find_by_username_ci(&state.pool, uname).await? else {
            return Err(WebError::NotFound("Target user not found".to_string()));
        };
        Some(u.user_id())
    } else {
        None
    };

    let ip_cidr = if let Some(raw_cidr) = form
        .ip_cidr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(
            raw_cidr
                .parse::<IpNetwork>()
                .map_err(|_| WebError::BadRequest("Invalid IP/CIDR syntax.".to_string()))?,
        )
    } else {
        None
    };
    let expires_at = form
        .expires_days
        .filter(|&d| d > 0)
        .map(|d| Utc::now() + Duration::days(d.min(3650)));

    let ban_id = ModRepo::create_ban(
        &state.pool,
        &form.scope,
        &form.reason,
        form.staff_notes.as_deref().unwrap_or(""),
        expires_at,
        sess.user.user_id(),
        target_uid,
        form.email_pattern.as_deref(),
        ip_cidr,
    )
    .await?;

    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "ban.create",
        "ban",
        Some(ban_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "scope": form.scope, "target_user_id": target_uid.map(|u| u.0) }),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/mod/bans")).into_response())
}

pub async fn mod_ban_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(ban_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    if !sess.identity.is_admin
        && !ctx
            .evaluator()
            .can_global(Some(&sess.identity), "mod.manage_bans")
    {
        return Err(WebError::Forbidden("Cannot manage bans.".to_string()));
    }
    ModRepo::delete_ban(&state.pool, ban_id).await?;
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "ban.delete",
        "ban",
        Some(ban_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({}),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/mod/bans")).into_response())
}

pub async fn mod_audit_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<AuditQuery>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    if !has_any_mod_access(&ctx, &auth) {
        return Err(WebError::Forbidden("Staff access required.".to_string()));
    }
    let rows = AuditRepo::list(
        &state.pool,
        q.action.as_deref(),
        q.target_type.as_deref(),
        100,
        0,
    )
    .await?;

    let vms: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|a| {
            serde_json::json!({
                "id": a.id,
                "actor": a.actor_name_snapshot,
                "action": a.action,
                "target_type": a.target_type,
                "target_id": a.target_id,
                "metadata": a.metadata.to_string(),
                "created_label": fmt_time(a.created_at).1,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/mod_audit.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Audit Log".to_string() },
            "theme": theme,
            "page_title": "Moderation Audit Log",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "action_filter": q.action.unwrap_or_default(),
            "target_type_filter": q.target_type.unwrap_or_default(),
            "entries": vms,
        }),
    )?;
    Ok(Html(html).into_response())
}
