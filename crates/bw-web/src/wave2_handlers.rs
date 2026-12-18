//! Wave 2 "Beyond Classic Forum" HTTP handlers:
//! - Optional non-intrusive SSE live updates (`GET /events/stream`)
//! - Zero-config Command Palette JSON (`GET /api/palette`)
//! - First-party `bw-reactions` toggle & admin management (`POST /plugins/reactions/toggle`, `POST /admin/reactions`)
//! - Custom Smiley Pack `.zip` upload (`POST /admin/smileys/pack`)
//! - Private Staff Notes on users & topics (`POST /mod/notes`, `POST /mod/notes/{id}/delete`)
//! - Self-serve "Download My Data" async ZIP exports (`POST /settings/account/export`, `GET /settings/account/export/{id}`)

use std::convert::Infallible;
use std::io::{Cursor, Read as _, Write as _};
use std::time::Duration;

use axum::Json;
use axum::extract::{Extension, Form, Multipart, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Redirect, Response};
use bw_core::media::strip_image_metadata;
use bw_core::types::{BoardId, PostId, TopicId, UserId};
use bw_db::admin::AdminRepo;
use bw_db::forum::ForumRepo;
use bw_db::jobs::JobsRepo;
use bw_db::moderation::AuditRepo;
use bw_db::wave2::{DataExportRepo, StaffNoteRepo};
use bw_plugins::reactions::ReactionsRepo;
use futures_util::stream;
use serde::Deserialize;
use sqlx::types::ipnetwork::IpNetwork;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use crate::auth_middleware::{AuthContext, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::error::WebError;
use crate::forum_handlers::{load_viewer_context, resource_path};
use crate::state::{AppState, LiveEvent};

#[derive(Debug, Deserialize)]
pub struct SseQuery {
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub topic_id: Option<i64>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub board_id: Option<i64>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub pm_id: Option<i64>,
    pub scope: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ReactionToggleForm {
    pub _csrf: Option<String>,
    pub post_id: i64,
    pub reaction_key: String,
}

#[derive(Debug, Deserialize)]
pub struct AdminReactionForm {
    pub _csrf: Option<String>,
    pub reaction_key: String,
    pub emoji: String,
    pub label: String,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub sort_order: Option<i32>,
    pub is_enabled: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct StaffNoteForm {
    pub _csrf: Option<String>,
    pub target_type: String,
    pub target_id: i64,
    pub body: String,
    pub next: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CsrfNextForm {
    pub _csrf: Option<String>,
    pub next: Option<String>,
}

/// Optional RBAC-checked Server-Sent Events stream for non-intrusive live reply banners,
/// unread notification/PM/mod badge updates, open-thread awareness, and board/PM activity.
pub async fn sse_events_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<SseQuery>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.settings.live_updates_enabled {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    if let Some(ref sess) = auth.session
        && sess.user.live_updates_mode == "off"
    {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }

    let eval = ctx.evaluator();
    let viewer = auth.session.as_ref().map(|s| &s.identity);
    let viewer_user_id = auth.session.as_ref().map(|s| s.user.id);
    let viewer_is_staff = auth
        .session
        .as_ref()
        .is_some_and(|s| s.identity.is_staff || s.identity.is_admin);
    let mod_badge_enabled = ctx.settings.live_updates_mod_badge;

    let subscribed_topic = if let Some(tid) = q.topic_id.filter(|&id| id > 0) {
        let Some(topic) = ForumRepo::get_topic(&state.pool, TopicId(tid)).await? else {
            return Err(WebError::NotFound("Topic not found".to_string()));
        };
        if !eval.can_board(viewer, "board.view", BoardId(topic.board_id)) {
            return Err(WebError::NotFound("Topic not found".to_string()));
        }
        Some((tid, topic.board_id))
    } else {
        None
    };

    let subscribed_board = if let Some(bid) = q.board_id.filter(|&id| id > 0) {
        if !eval.can_board(viewer, "board.view", BoardId(bid)) {
            return Err(WebError::NotFound("Board not found".to_string()));
        }
        Some(bid)
    } else {
        None
    };

    let subscribed_pm = if let Some(cid) = q.pm_id.filter(|&id| id > 0) {
        let Some(ref sess) = auth.session else {
            return Err(WebError::Unauthorized(
                "Authentication required".to_string(),
            ));
        };
        if bw_db::pm::PmRepo::get_conversation_for_user(&state.pool, cid, sess.user.user_id())
            .await?
            .is_none()
        {
            return Err(WebError::NotFound("Conversation not found".to_string()));
        }
        Some(cid)
    } else {
        None
    };

    let allowed_board_ids: std::collections::HashSet<i64> =
        ctx.allowed_boards.iter().map(|b| b.0).collect();
    let subscribe_activity_bar = matches!(
        q.scope.as_deref(),
        Some("index" | "board" | "unread" | "recent")
    ) || subscribed_board.is_some();

    let rx = state.live_tx.subscribe();

    struct SseSubscriberGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);
    impl Drop for SseSubscriberGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    state
        .sse_active_subscribers
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let sub_guard = SseSubscriberGuard(std::sync::Arc::clone(&state.sse_active_subscribers));
    let lag_counter = std::sync::Arc::clone(&state.sse_lagged_events);

    let event_stream = stream::unfold((rx, sub_guard), move |(mut rx, sub_guard)| {
        let allowed_boards = allowed_board_ids.clone();
        let lag_counter = std::sync::Arc::clone(&lag_counter);
        async move {
            loop {
                match rx.recv().await {
                    Ok(LiveEvent::TopicReply {
                        topic_id,
                        board_id,
                        post_id,
                        author_id,
                        author_name,
                    }) => {
                        if viewer_user_id.is_some() && viewer_user_id == author_id {
                            continue;
                        }
                        if subscribed_topic == Some((topic_id, board_id)) {
                            let payload = serde_json::json!({
                                "topic_id": topic_id,
                                "post_id": post_id,
                                "author_name": author_name,
                            })
                            .to_string();
                            let ev = Event::default().event("topic_reply").data(payload);
                            return Some((Ok::<Event, Infallible>(ev), (rx, sub_guard)));
                        }
                    }
                    Ok(LiveEvent::UserAlert {
                        user_id,
                        kind,
                        title,
                        url,
                    }) => {
                        if viewer_user_id == Some(user_id) {
                            let payload = serde_json::json!({
                                "kind": kind,
                                "title": title,
                                "url": url,
                            })
                            .to_string();
                            let ev = Event::default().event("user_alert").data(payload);
                            return Some((Ok(ev), (rx, sub_guard)));
                        }
                    }
                    Ok(LiveEvent::BoardActivity {
                        board_id,
                        topic_id,
                        post_id,
                        author_id,
                    }) => {
                        if viewer_user_id.is_some() && viewer_user_id == author_id {
                            continue;
                        }
                        if !allowed_boards.contains(&board_id) {
                            continue;
                        }
                        let matches_board = subscribed_board.is_none_or(|bid| bid == board_id);
                        if subscribe_activity_bar && matches_board {
                            let payload = serde_json::json!({
                                "board_id": board_id,
                                "topic_id": topic_id,
                                "post_id": post_id,
                            })
                            .to_string();
                            let ev = Event::default().event("board_activity").data(payload);
                            return Some((Ok(ev), (rx, sub_guard)));
                        } else if viewer_user_id.is_some() {
                            let payload = serde_json::json!({
                                "board_id": board_id,
                                "topic_id": topic_id,
                            })
                            .to_string();
                            let ev = Event::default().event("unread_bump").data(payload);
                            return Some((Ok(ev), (rx, sub_guard)));
                        }
                    }
                    Ok(LiveEvent::TopicLockChanged {
                        topic_id,
                        board_id,
                        is_locked,
                        actor_id,
                    }) => {
                        if viewer_user_id.is_some() && viewer_user_id == actor_id {
                            continue;
                        }
                        if subscribed_topic == Some((topic_id, board_id)) {
                            let payload = serde_json::json!({
                                "topic_id": topic_id,
                                "is_locked": is_locked,
                            })
                            .to_string();
                            let ev = Event::default().event("topic_lock").data(payload);
                            return Some((Ok(ev), (rx, sub_guard)));
                        }
                    }
                    Ok(LiveEvent::PostEdited {
                        topic_id,
                        board_id,
                        post_id,
                        editor_id,
                        editor_name,
                    }) => {
                        if viewer_user_id.is_some() && viewer_user_id == editor_id {
                            continue;
                        }
                        if subscribed_topic == Some((topic_id, board_id)) {
                            let payload = serde_json::json!({
                                "topic_id": topic_id,
                                "post_id": post_id,
                                "editor_name": editor_name,
                            })
                            .to_string();
                            let ev = Event::default().event("post_edited").data(payload);
                            return Some((Ok(ev), (rx, sub_guard)));
                        }
                    }
                    Ok(LiveEvent::PostDeleted {
                        topic_id,
                        board_id,
                        post_id,
                        actor_id,
                        is_deleted,
                    }) => {
                        if viewer_user_id.is_some() && viewer_user_id == actor_id {
                            continue;
                        }
                        if subscribed_topic == Some((topic_id, board_id)) {
                            let payload = serde_json::json!({
                                "topic_id": topic_id,
                                "post_id": post_id,
                                "is_deleted": is_deleted,
                            })
                            .to_string();
                            let ev = Event::default().event("post_deleted").data(payload);
                            return Some((Ok(ev), (rx, sub_guard)));
                        }
                    }
                    Ok(LiveEvent::PmMessage {
                        conversation_id,
                        message_id,
                        sender_id,
                        sender_name,
                        recipient_ids,
                    }) => {
                        if viewer_user_id == Some(sender_id) {
                            continue;
                        }
                        if subscribed_pm == Some(conversation_id)
                            && viewer_user_id.is_some_and(|uid| recipient_ids.contains(&uid))
                        {
                            let payload = serde_json::json!({
                                "conversation_id": conversation_id,
                                "message_id": message_id,
                                "sender_name": sender_name,
                            })
                            .to_string();
                            let ev = Event::default().event("pm_message").data(payload);
                            return Some((Ok(ev), (rx, sub_guard)));
                        }
                    }
                    Ok(LiveEvent::ReactionUpdate {
                        topic_id,
                        board_id,
                        post_id,
                        reaction_key,
                        count,
                        actor_id,
                    }) => {
                        if viewer_user_id.is_some() && viewer_user_id == actor_id {
                            continue;
                        }
                        if subscribed_topic == Some((topic_id, board_id)) {
                            let payload = serde_json::json!({
                                "post_id": post_id,
                                "reaction_key": reaction_key,
                                "count": count,
                            })
                            .to_string();
                            let ev = Event::default().event("reaction_update").data(payload);
                            return Some((Ok(ev), (rx, sub_guard)));
                        }
                    }
                    Ok(LiveEvent::PollUpdate {
                        topic_id,
                        board_id,
                        poll_id,
                        total_voters,
                        choices,
                        actor_id,
                    }) => {
                        if viewer_user_id.is_some() && viewer_user_id == actor_id {
                            continue;
                        }
                        if subscribed_topic == Some((topic_id, board_id)) {
                            let choices_json = choices.map(|list| {
                                list.into_iter()
                                    .map(|(id, votes, pct)| {
                                        serde_json::json!({
                                            "id": id,
                                            "vote_count": votes,
                                            "pct": pct,
                                        })
                                    })
                                    .collect::<Vec<_>>()
                            });
                            let payload = serde_json::json!({
                                "poll_id": poll_id,
                                "total_voters": total_voters,
                                "choices": choices_json,
                            })
                            .to_string();
                            let ev = Event::default().event("poll_update").data(payload);
                            return Some((Ok(ev), (rx, sub_guard)));
                        }
                    }
                    Ok(LiveEvent::ModQueueUpdate { delta, kind }) => {
                        if viewer_is_staff && mod_badge_enabled {
                            let payload = serde_json::json!({
                                "delta": delta,
                                "kind": kind,
                            })
                            .to_string();
                            let ev = Event::default().event("mod_queue").data(payload);
                            return Some((Ok(ev), (rx, sub_guard)));
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        lag_counter.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }
        }
    });

    let mut resp = Sse::new(event_stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(25))
                .text("ping"),
        )
        .into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    resp.headers_mut().insert(
        header::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    Ok(resp)
}

/// Returns RBAC-filtered board list and navigation shortcuts for the `Ctrl+K` / `/` Command Palette.
pub async fn command_palette_api_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Json<serde_json::Value>, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let allowed_set: std::collections::HashSet<BoardId> =
        ctx.allowed_boards.iter().copied().collect();
    let (_, all_boards) = ForumRepo::list_categories_and_boards(&state.pool).await?;

    let mut items: Vec<serde_json::Value> = vec![
        serde_json::json!({ "group": "Navigation", "label": "Board Index", "url": state.urls.url_for("/") }),
        serde_json::json!({ "group": "Navigation", "label": "Recent Posts", "url": state.urls.url_for("/recent") }),
        serde_json::json!({ "group": "Navigation", "label": "Search Forum", "url": state.urls.url_for("/search") }),
        serde_json::json!({ "group": "Navigation", "label": "Members Directory", "url": state.urls.url_for("/members") }),
        serde_json::json!({ "group": "Navigation", "label": "Who's Online", "url": state.urls.url_for("/who") }),
        serde_json::json!({ "group": "Navigation", "label": "Activity Statistics", "url": state.urls.url_for("/plugins/activity") }),
        serde_json::json!({ "group": "Navigation", "label": "Activity History", "url": state.urls.url_for("/plugins/activity?tab=history") }),
        serde_json::json!({ "group": "Navigation", "label": "Posting Rhythm Heatmap", "url": state.urls.url_for("/plugins/activity?tab=rhythm") }),
    ];

    if let Some(ref sess) = auth.session {
        items.push(serde_json::json!({ "group": "Account", "label": "Unread Posts", "url": state.urls.url_for("/unread") }));
        items.push(serde_json::json!({ "group": "Account", "label": "Watched Boards & Topics", "url": state.urls.url_for("/watched") }));
        items.push(serde_json::json!({ "group": "Account", "label": "My Bookmarks", "url": state.urls.url_for("/plugins/bookmarks") }));
        items.push(serde_json::json!({ "group": "Account", "label": "Private Messages", "url": state.urls.url_for("/messages") }));
        items.push(serde_json::json!({ "group": "Account", "label": "Notifications", "url": state.urls.url_for("/notifications") }));
        items.push(serde_json::json!({ "group": "Account", "label": "Account & Passkey Settings", "url": state.urls.url_for("/settings/account") }));
        if sess.identity.is_staff || sess.identity.is_admin {
            items.push(serde_json::json!({ "group": "Staff", "label": "Moderation Dashboard", "url": state.urls.url_for("/mod") }));
            items.push(serde_json::json!({ "group": "Staff", "label": "Approval Queue", "url": state.urls.url_for("/mod/approval") }));
        }
        if sess.identity.is_admin {
            items.push(serde_json::json!({ "group": "Admin", "label": "Admin Control Panel", "url": state.urls.url_for("/admin") }));
            items.push(serde_json::json!({ "group": "Admin", "label": "Feature Packs & Catalog", "url": state.urls.url_for("/admin/features") }));
            items.push(serde_json::json!({ "group": "Admin", "label": "Manage Boards", "url": state.urls.url_for("/admin/boards") }));
            items.push(serde_json::json!({ "group": "Admin", "label": "Announcements", "url": state.urls.url_for("/admin/announcements") }));
            items.push(serde_json::json!({ "group": "Admin", "label": "Plugins & WASM", "url": state.urls.url_for("/admin/plugins") }));
            items.push(serde_json::json!({ "group": "Admin", "label": "Webhooks", "url": state.urls.url_for("/admin/webhooks") }));
            items.push(serde_json::json!({ "group": "Admin", "label": "Maintenance & Jobs", "url": state.urls.url_for("/admin/maintenance") }));
        }
    }

    for b in all_boards {
        if allowed_set.contains(&BoardId(b.id)) {
            items.push(serde_json::json!({
                "group": "Boards",
                "label": b.name,
                "url": state.urls.url_for(&resource_path("boards", b.id, &b.slug)),
            }));
        }
    }

    Ok(Json(serde_json::json!({ "items": items })))
}

/// First-party `bw-reactions` toggle endpoint (`POST /plugins/reactions/toggle`).
pub async fn reaction_toggle_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Form(form): Form<ReactionToggleForm>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("reactions").await {
        return Err(WebError::NotFound(
            "Reactions plugin is disabled".to_string(),
        ));
    }
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let Some(post) = ForumRepo::get_post(&state.pool, PostId(form.post_id)).await? else {
        return Err(WebError::NotFound("Post not found".to_string()));
    };
    let board_id = BoardId(post.board_id);
    if !eval.can_board(Some(&sess.identity), "board.view", board_id) || post.deleted_at.is_some() {
        return Err(WebError::NotFound("Post not found".to_string()));
    }

    let (active, count) = ReactionsRepo::toggle(
        &state.pool,
        PostId(post.id),
        sess.user.user_id(),
        &form.reaction_key,
    )
    .await?;

    let _ = state.live_tx.send(LiveEvent::ReactionUpdate {
        topic_id: post.topic_id,
        board_id: post.board_id,
        post_id: post.id,
        reaction_key: form.reaction_key.clone(),
        count,
        actor_id: Some(sess.user.id),
    });

    let wants_json = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("application/json"));
    if wants_json {
        return Ok(Json(serde_json::json!({
            "ok": true,
            "post_id": post.id,
            "reaction_key": form.reaction_key,
            "active": active,
            "count": count,
        }))
        .into_response());
    }

    Ok(Redirect::to(&state.urls.url_for(&format!("/posts/{}", post.id))).into_response())
}

/// Admin endpoint to add or update a configurable reaction type.
pub async fn admin_reaction_upsert_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Form(form): Form<AdminReactionForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Administrator access required.".to_string(),
        ));
    }
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let enabled = matches!(
        form.is_enabled.as_deref(),
        None | Some("1" | "true" | "on" | "yes")
    );
    ReactionsRepo::upsert_type(
        &state.pool,
        &form.reaction_key,
        &form.emoji,
        &form.label,
        form.sort_order.unwrap_or(10),
        enabled,
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/fields")).into_response())
}

/// Admin custom smiley pack `.zip` upload: extracts PNG/GIF/WebP images, strips EXIF, stores
/// in `BlobStore`, and registers `:basename:` smileys in PostgreSQL.
pub async fn admin_smiley_pack_upload_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Administrator access required.".to_string(),
        ));
    }

    let mut csrf_field: Option<String> = None;
    let mut zip_bytes: Option<Vec<u8>> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| WebError::BadRequest(e.to_string()))?
    {
        match field.name() {
            Some("_csrf") => {
                csrf_field = field.text().await.ok();
            }
            Some("pack") | Some("file") => {
                let data = field
                    .bytes()
                    .await
                    .map_err(|e| WebError::BadRequest(e.to_string()))?;
                if data.len() > 10 * 1024 * 1024 {
                    return Err(WebError::BadRequest(
                        "Smiley pack exceeds 10 MiB limit.".to_string(),
                    ));
                }
                zip_bytes = Some(data.to_vec());
            }
            _ => {}
        }
    }
    verify_csrf(&state, &headers, sess, csrf_field.as_deref())?;
    let Some(raw_zip) = zip_bytes else {
        return Err(WebError::BadRequest(
            "Missing smiley pack zip file.".to_string(),
        ));
    };

    let mut archive = ZipArchive::new(Cursor::new(raw_zip))
        .map_err(|e| WebError::BadRequest(format!("Invalid zip archive: {e}")))?;
    let mut imported = 0usize;

    for i in 0..archive.len().min(100) {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| WebError::BadRequest(e.to_string()))?;
        if entry.is_dir() || entry.size() > 512 * 1024 {
            continue;
        }
        let name = entry
            .name()
            .map_err(|e| WebError::BadRequest(e.to_string()))?
            .replace('\\', "/");
        if name.starts_with('/') || name.contains("..") {
            continue;
        }
        let fname = name.rsplit('/').next().unwrap_or("");
        let lower = fname.to_ascii_lowercase();
        let (mime, ext) = if lower.ends_with(".png") {
            ("image/png", "png")
        } else if lower.ends_with(".gif") {
            ("image/gif", "gif")
        } else if lower.ends_with(".webp") {
            ("image/webp", "webp")
        } else {
            continue;
        };
        let stem: String = fname
            .strip_suffix(&format!(".{ext}"))
            .or_else(|| fname.rsplit_once('.').map(|(s, _)| s))
            .unwrap_or("")
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .take(24)
            .collect();
        if stem.is_empty() {
            continue;
        }

        let mut buf = Vec::new();
        if entry.read_to_end(&mut buf).is_err() || buf.is_empty() {
            continue;
        }
        let clean_bytes = strip_image_metadata(mime, &buf);
        let key = format!("smileys/{stem}.{ext}");
        if state
            .blob_store
            .put(&key, bytes::Bytes::from(clean_bytes))
            .await
            .is_ok()
        {
            let code = format!(":{stem}:");
            let img_url = state.urls.url_for(&format!("/assets/smileys/{stem}.{ext}"));
            if AdminRepo::create_smiley(&state.pool, &code, &img_url, &stem, 10, true)
                .await
                .is_ok()
            {
                imported += 1;
            }
        }
    }

    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.smileys.pack_upload",
        "smiley",
        None,
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "imported": imported }),
    )
    .await?;

    Ok(Redirect::to(&state.urls.url_for("/admin/fields")).into_response())
}

/// Private Staff Note creation (`POST /mod/notes`) — strictly staff/admin only.
pub async fn mod_staff_note_create_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Form(form): Form<StaffNoteForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    if !sess.identity.is_staff && !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Staff permission required.".to_string(),
        ));
    }
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    StaffNoteRepo::create(
        &state.pool,
        &form.target_type,
        form.target_id,
        sess.user.user_id(),
        &sess.user.display_name,
        &form.body,
    )
    .await?;

    let target = form
        .next
        .as_deref()
        .filter(|n| state.urls.is_safe_next_url(n))
        .map_or_else(
            || {
                if form.target_type == "topic" {
                    state.urls.url_for(&format!("/topics/{}", form.target_id))
                } else {
                    state.urls.url_for(&format!("/users/{}", form.target_id))
                }
            },
            ToOwned::to_owned,
        );
    Ok(Redirect::to(&target).into_response())
}

/// Private Staff Note deletion (`POST /mod/notes/{id}/delete`) — strictly staff/admin only.
pub async fn mod_staff_note_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(note_id): Path<i64>,
    Form(form): Form<CsrfNextForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    if !sess.identity.is_staff && !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Staff permission required.".to_string(),
        ));
    }
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    StaffNoteRepo::delete(&state.pool, note_id).await?;
    let target = form
        .next
        .as_deref()
        .filter(|n| state.urls.is_safe_next_url(n))
        .map_or_else(|| state.urls.url_for("/mod"), ToOwned::to_owned);
    Ok(Redirect::to(&target).into_response())
}

/// Requests an async "Download My Data" ZIP export (`POST /settings/account/export`).
pub async fn account_export_request_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Form(form): Form<CsrfNextForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let export = DataExportRepo::create_pending(&state.pool, sess.user.user_id()).await?;
    JobsRepo::enqueue(
        &state.pool,
        "user.export_data",
        serde_json::json!({
            "export_id": export.id,
            "user_id": sess.user.id,
        }),
        2,
        None,
        3,
    )
    .await?;

    Ok(Redirect::to(&state.urls.url_for("/settings/account")).into_response())
}

/// Downloads a completed "Download My Data" ZIP export (`GET /settings/account/export/{id}`),
/// strictly enforcing owner-only authorization.
pub async fn account_export_download_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(export_id): Path<i64>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    let Some(export) = DataExportRepo::get(&state.pool, export_id).await? else {
        return Err(WebError::NotFound("Export not found".to_string()));
    };
    if export.user_id != sess.user.id {
        return Err(WebError::Forbidden("Access denied".to_string()));
    }
    if export.status != "ready" {
        return Err(WebError::BadRequest(
            "Export is not ready yet; refresh in a moment.".to_string(),
        ));
    }
    let Some(storage_key) = export.storage_key.as_deref() else {
        return Err(WebError::NotFound("Export file missing".to_string()));
    };
    let Some(bytes) = state
        .blob_store
        .get(storage_key)
        .await
        .map_err(|e| WebError::Internal(e.to_string()))?
    else {
        return Err(WebError::NotFound("Export file missing".to_string()));
    };

    let mut resp = (StatusCode::OK, bytes).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    if let Ok(hv) = HeaderValue::from_str(&format!(
        "attachment; filename=\"boardwright-my-data-{}.zip\"",
        export.id
    )) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, hv);
    }
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(resp)
}

/// Builds a member's self-serve GDPR data export ZIP (`profile.json`, `posts.json`,
/// `pm_messages.json`, `README.txt`) and writes it to `BlobStore`.
pub async fn build_user_data_export_zip(
    state: &AppState,
    user_id: UserId,
    export_id: i64,
) -> Result<(), String> {
    let profile_row: Option<(i64, String, String, String, chrono::DateTime<chrono::Utc>)> =
        sqlx::query_as(
            "SELECT id, username, display_name, email, created_at FROM users WHERE id = $1",
        )
        .bind(user_id.0)
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| e.to_string())?;
    let Some((uid, username, display_name, email, created_at)) = profile_row else {
        let _ = DataExportRepo::mark_failed(&state.pool, export_id, "user not found").await;
        return Err("user not found".to_string());
    };

    let posts: Vec<(
        i64,
        i64,
        String,
        String,
        String,
        chrono::DateTime<chrono::Utc>,
    )> = sqlx::query_as(
        "SELECT id, topic_id, subject, body_raw, body_format, created_at
             FROM posts
             WHERE author_id = $1 AND deleted_at IS NULL
             ORDER BY created_at ASC, id ASC",
    )
    .bind(uid)
    .fetch_all(&state.pool)
    .await
    .map_err(|e| e.to_string())?;

    let pms: Vec<(i64, i64, String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT id, conversation_id, body_raw, created_at
         FROM pm_messages
         WHERE sender_id = $1
         ORDER BY created_at ASC, id ASC",
    )
    .bind(uid)
    .fetch_all(&state.pool)
    .await
    .map_err(|e| e.to_string())?;

    let profile_json = serde_json::to_string_pretty(&serde_json::json!({
        "id": uid,
        "username": username,
        "display_name": display_name,
        "email": email,
        "created_at": created_at.to_rfc3339(),
    }))
    .map_err(|e| e.to_string())?;

    let posts_json = serde_json::to_string_pretty(
        &posts
            .iter()
            .map(|(id, tid, subj, body, fmt, ts)| {
                serde_json::json!({
                    "id": id,
                    "topic_id": tid,
                    "subject": subj,
                    "body_raw": body,
                    "body_format": fmt,
                    "created_at": ts.to_rfc3339(),
                })
            })
            .collect::<Vec<_>>(),
    )
    .map_err(|e| e.to_string())?;

    let pms_json = serde_json::to_string_pretty(
        &pms.iter()
            .map(|(id, cid, body, ts)| {
                serde_json::json!({
                    "id": id,
                    "conversation_id": cid,
                    "body_raw": body,
                    "created_at": ts.to_rfc3339(),
                })
            })
            .collect::<Vec<_>>(),
    )
    .map_err(|e| e.to_string())?;

    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default();
        zip.start_file("README.txt", opts)
            .map_err(|e| e.to_string())?;
        zip.write_all(
            b"Boardwright Self-Serve Personal Data Export\nContains your profile metadata, authored posts, and authored PM messages.\n",
        )
        .map_err(|e| e.to_string())?;
        zip.start_file("profile.json", opts)
            .map_err(|e| e.to_string())?;
        zip.write_all(profile_json.as_bytes())
            .map_err(|e| e.to_string())?;
        zip.start_file("posts.json", opts)
            .map_err(|e| e.to_string())?;
        zip.write_all(posts_json.as_bytes())
            .map_err(|e| e.to_string())?;
        zip.start_file("pm_messages.json", opts)
            .map_err(|e| e.to_string())?;
        zip.write_all(pms_json.as_bytes())
            .map_err(|e| e.to_string())?;
        zip.finish().map_err(|e| e.to_string())?;
    }

    let zip_bytes = cursor.into_inner();
    let byte_size = i64::try_from(zip_bytes.len()).unwrap_or(0);
    let storage_key = format!("exports/{uid}/export_{export_id}.zip");
    if let Err(e) = state
        .blob_store
        .put(&storage_key, bytes::Bytes::from(zip_bytes))
        .await
    {
        let _ = DataExportRepo::mark_failed(&state.pool, export_id, &e.to_string()).await;
        return Err(e.to_string());
    }
    DataExportRepo::mark_ready(&state.pool, export_id, &storage_key, byte_size)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Serves custom smiley pack images stored in `BlobStore` under `smileys/{filename}`.
pub async fn smiley_asset_get(
    State(state): State<AppState>,
    Path(filename): Path<String>,
) -> Result<Response, WebError> {
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
    {
        return Err(WebError::BadRequest("Invalid smiley filename".to_string()));
    }
    let lower = filename.to_ascii_lowercase();
    let content_type = if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else {
        return Err(WebError::NotFound("Smiley not found".to_string()));
    };
    let key = format!("smileys/{filename}");
    let Some(bytes) = state
        .blob_store
        .get(&key)
        .await
        .map_err(|_| WebError::NotFound("Smiley not found".to_string()))?
    else {
        return Err(WebError::NotFound("Smiley not found".to_string()));
    };

    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    Ok((StatusCode::OK, headers, bytes).into_response())
}
