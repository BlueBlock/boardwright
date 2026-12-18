//! Real-time live thread & catch-up endpoints (`BP-028`, `BP-030`, `BP-033`, `BP-035`, `BP-036`):
//! - `GET /topics/{topic_id}/posts/after/{last_post_id}` — click-to-append / opt-in auto-load HTML fragment
//! - `GET /api/live/catchup` — lightweight reconnect & tab-wake catch-up sync
//! - `GET /posts/{post_id}/fragment` — single post refresh after live edit/restore
//! - `GET /messages/{id}/after/{last_msg_id}` — live PM thread incoming message fragment
//! - `GET /api/presence/panel` — dynamic Who's Online & Users Viewing partial refresh

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use bw_core::read_state::should_advance_topic_read;
use bw_core::types::{BoardId, PostId, TopicId, UserId};
use bw_db::beyond::{SolutionRepo, ThreadmarkRepo};
use bw_db::forum::ForumRepo;
use bw_db::media::MediaRepo;
use bw_db::pm::PmRepo;
use bw_db::presence::{ONLINE_WINDOW_MINUTES, PresenceRepo};
use bw_db::read_state::ReadStateRepo;
use bw_db::social::IgnoreRepo;
use bw_plugins::reactions::ReactionsRepo;
use chrono::Utc;
use serde::Deserialize;

use crate::auth_middleware::AuthContext;
use crate::error::WebError;
use crate::forum_handlers::{
    canonical_url_for, effective_posts_per_page, fmt_time, format_post_share_refs, human_size,
    load_viewer_context, resolve_page_theme, resource_path,
};
use crate::state::AppState;
use crate::url::slugify;

#[derive(Debug, Deserialize)]
pub struct PostsAfterQuery {
    pub page: Option<i64>,
    pub rendered_count: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct LiveCatchupQuery {
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub topic_id: Option<i64>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub last_post_id: Option<i64>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub pm_id: Option<i64>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub last_pm_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct PresencePanelQuery {
    pub scope: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub id: Option<i64>,
}

/// Returns server-rendered post cards strictly newer than `last_post_id` in `topic_id`,
/// preserving numbered pagination (`NON_GOALS.md` #5) by capping in-place appends at the
/// current page's remaining slot capacity and returning a next-page link for overflow.
pub async fn topic_posts_after_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path((topic_id_raw, last_post_id_raw)): Path<(i64, i64)>,
    Query(q): Query<PostsAfterQuery>,
) -> Result<Response, WebError> {
    let topic_id = TopicId(topic_id_raw);
    let last_post_id = PostId(last_post_id_raw.max(0));
    let (topic_opt, ctx) = tokio::try_join!(
        async {
            ForumRepo::get_topic(&state.pool, topic_id)
                .await
                .map_err(WebError::from)
        },
        load_viewer_context(&state, &auth),
    )?;

    let Some(topic) = topic_opt else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    let eval = ctx.evaluator();
    let viewer = auth.session.as_ref().map(|s| &s.identity);
    let board_id = BoardId(topic.board_id);
    if !eval.can_board(viewer, "board.view", board_id)
        || topic.deleted_at.is_some()
        || !topic.is_approved
    {
        return Err(WebError::NotFound("Topic not found".to_string()));
    }

    let Some(board) = ForumRepo::get_board(&state.pool, board_id).await? else {
        return Err(WebError::NotFound("Board not found".to_string()));
    };

    let eff_ppp = i64::from(effective_posts_per_page(&auth, &ctx.settings));
    let current_page = q.page.unwrap_or(1).max(1);
    let rendered_count = q.rendered_count.unwrap_or(0).clamp(0, eff_ppp);
    let remaining_slots = (eff_ppp - rendered_count).max(0);

    // Fetch up to remaining_slots + 1 so we know if replies spilled onto page + 1.
    let fetch_limit = (remaining_slots + 1).max(1);
    let mut new_posts =
        ForumRepo::list_topic_posts_after(&state.pool, topic_id, last_post_id, fetch_limit).await?;

    let topic_base_url = state
        .urls
        .url_for(&resource_path("topics", topic.id, &topic.slug));
    let mut has_more_on_next_page = false;
    let mut next_page_url: Option<String> = None;
    let next_page = current_page + 1;

    if i64::try_from(new_posts.len()).unwrap_or(0) > remaining_slots {
        has_more_on_next_page = true;
        let split_at = usize::try_from(remaining_slots).unwrap_or(0);
        let overflow = new_posts.split_off(split_at);
        if let Some(first_overflow) = overflow.first() {
            next_page_url = Some(format!(
                "{topic_base_url}?page={next_page}#post-{}",
                first_overflow.id
            ));
        }
    }

    if new_posts.is_empty() {
        return Ok(Json(serde_json::json!({
            "ok": true,
            "posts_html": "",
            "count": 0,
            "last_post_id": last_post_id.0,
            "has_more_on_next_page": has_more_on_next_page,
            "next_page": next_page,
            "next_page_url": next_page_url,
            "is_locked": topic.is_locked,
            "unread_badge": ctx.unread_badge,
        }))
        .into_response());
    }

    let base_ordinal =
        ForumRepo::count_topic_posts_up_to(&state.pool, topic_id, last_post_id).await?;
    let post_ids: Vec<PostId> = new_posts.iter().map(|p| PostId(p.id)).collect();
    let max_new_post_id = new_posts
        .iter()
        .map(|p| p.id)
        .max()
        .unwrap_or(last_post_id.0);

    let (attachments_map, ignored_map, threadmarks, enable_solutions, solution_post_id, reply_ban) =
        tokio::try_join!(
            MediaRepo::list_attachments_for_posts(&state.pool, &post_ids),
            async {
                if let Some(ref sess) = auth.session {
                    IgnoreRepo::get_ignored_map(&state.pool, sess.user.user_id()).await
                } else {
                    Ok(HashMap::new())
                }
            },
            ThreadmarkRepo::list_for_topic(&state.pool, topic_id),
            SolutionRepo::board_solutions_enabled(&state.pool, board_id),
            SolutionRepo::get_topic_solution_post_id(&state.pool, topic_id),
            async {
                if let Some(ref sess) = auth.session {
                    ForumRepo::get_topic_reply_ban(&state.pool, topic_id, sess.user.user_id()).await
                } else {
                    Ok(None)
                }
            },
        )?;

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

    let viewer_is_staff = auth
        .session
        .as_ref()
        .is_some_and(|s| s.identity.is_staff || s.identity.is_admin);
    let author_ids: Vec<i64> = new_posts.iter().filter_map(|p| p.author_id).collect();
    let online_authors = PresenceRepo::online_user_ids(
        &state.pool,
        &author_ids,
        viewer_is_staff,
        auth.session.as_ref().map(|s| s.user.user_id()),
        ONLINE_WINDOW_MINUTES,
    )
    .await
    .unwrap_or_default();

    let mut rendered_bodies: Vec<String> = new_posts
        .iter()
        .map(|p| p.body_html_cache.clone())
        .collect();
    crate::v156_handlers::apply_mirrored_images_to_bodies(
        &state,
        ctx.settings.mirror_external_images,
        &mut rendered_bodies,
    )
    .await;

    let now = Utc::now();
    let can_reply = eval.can_reply_to_topic(
        viewer,
        board_id,
        topic.is_locked,
        reply_ban.as_ref().map(|b| b.expires_at),
        now,
    );
    let can_mod_delete = eval.can_board(viewer, "mod.delete_any", board_id);
    let can_mod_approve = eval.can_board(viewer, "mod.approve_posts", board_id);
    let is_topic_op = auth
        .session
        .as_ref()
        .is_some_and(|s| topic.author_id == Some(s.user.id));
    let is_board_mod = auth
        .session
        .as_ref()
        .is_some_and(|s| eval.can_moderate_board(&s.identity, board_id));
    let can_manage_threadmarks = ctx.settings.feature_threadmarks && (is_topic_op || is_board_mod);
    let can_mark_solution =
        ctx.settings.feature_solutions && enable_solutions && (is_topic_op || is_board_mod);
    let threadmark_map: HashMap<i64, (String, String)> = threadmarks
        .iter()
        .map(|tm| (tm.post_id, (tm.label.clone(), tm.category.clone())))
        .collect();
    let hide_avatars = auth.session.as_ref().is_some_and(|s| s.user.hide_avatars);
    let hide_signatures = auth
        .session
        .as_ref()
        .is_some_and(|s| s.user.hide_signatures);

    let mut post_vms = Vec::with_capacity(new_posts.len());
    for (idx, p) in new_posts.into_iter().enumerate() {
        let ordinal = base_ordinal + i64::try_from(idx).unwrap_or(0) + 1;
        let (created_iso, created_label) = fmt_time(p.created_at);
        let edited_label = p.edited_at.map(|ts| fmt_time(ts).1);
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
            "is_deleted": p.deleted_at.is_some(),
            "is_unapproved": !p.is_approved,
            "can_delete": can_delete_post,
            "can_approve": can_mod_approve && !p.is_approved,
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
            "author_avatar_url": if p.author_has_avatar && !hide_avatars {
                p.author_id.map(|uid| state.urls.url_for(&format!("/avatars/{uid}")))
            } else {
                None
            },
            "author_joined_label": p.author_joined_at.map(|ts| ts.format("%b %Y").to_string()),
            "author_signature_html": if hide_signatures { "" } else { &p.author_signature_html },
            "permalink_url": state.urls.url_for(&post_rel_path),
            "canonical_permalink_url": canonical_permalink_url,
            "share_title": share_title,
            "share_ref_md": share_ref_md,
            "share_ref_bbcode": share_ref_bbcode,
            "created_iso": created_iso,
            "created_label": created_label,
            "is_new": true,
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

    // Advance topic_read_state for the newly loaded visible posts.
    let mut updated_unread_badge = ctx.unread_badge.clone();
    if let Some(ref sess) = auth.session {
        let pre_cut =
            ReadStateRepo::effective_cutoff(&state.pool, sess.user.user_id(), board_id, topic_id)
                .await?;
        if should_advance_topic_read(Some(PostId(max_new_post_id)), pre_cut) {
            ReadStateRepo::advance_topic_read(
                &state.pool,
                sess.user.user_id(),
                topic_id,
                PostId(max_new_post_id),
            )
            .await?;
            let cnt = ReadStateRepo::unread_badge_count(
                &state.pool,
                sess.user.user_id(),
                sess.user.read_cutoff(),
                &ctx.allowed_boards,
            )
            .await?;
            updated_unread_badge = if cnt >= 100 {
                "99+".to_string()
            } else {
                cnt.to_string()
            };
        }
    }

    let is_members_only_link = !state.allow_guest_access.load(Ordering::Relaxed)
        || !eval.can_board(None, "board.view", board_id);
    let default_post_format_str = match ctx.settings.default_post_format {
        bw_core::types::BodyFormat::Markdown => "markdown",
        bw_core::types::BodyFormat::SmfBbcode => "smf_bbcode",
    };
    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, Some(&board));
    let tid = theme.id.clone();
    let count = post_vms.len();
    let posts_html = state.themes.load().render(
        &tid,
        "partials/post_cards_fragment.html",
        serde_json::json!({
            "theme": theme,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
            "viewer_is_staff": viewer_is_staff,
            "reactions_enabled": reactions_enabled,
            "can_reply": can_reply,
            "default_post_format": default_post_format_str,
            "topic": {
                "id": topic.id,
                "board_id": topic.board_id,
                "title": topic.title,
                "is_locked": topic.is_locked,
                "is_members_only_link": is_members_only_link,
            },
            "posts": post_vms,
        }),
    )?;

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );

    Ok((
        StatusCode::OK,
        headers,
        Json(serde_json::json!({
            "ok": true,
            "posts_html": posts_html,
            "count": count,
            "last_post_id": max_new_post_id,
            "has_more_on_next_page": has_more_on_next_page,
            "next_page": next_page,
            "next_page_url": next_page_url,
            "is_locked": topic.is_locked,
            "unread_badge": updated_unread_badge,
        })),
    )
        .into_response())
}

/// Lightweight reconnect / tab-wake catch-up endpoint (`GET /api/live/catchup`, `BP-030`).
pub async fn live_catchup_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<LiveCatchupQuery>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let viewer = auth.session.as_ref().map(|s| &s.identity);
    let viewer_is_staff = auth
        .session
        .as_ref()
        .is_some_and(|s| s.identity.is_staff || s.identity.is_admin);

    let topic_info = if let Some(tid_raw) = q.topic_id.filter(|&id| id > 0) {
        if let Some(topic) = ForumRepo::get_topic(&state.pool, TopicId(tid_raw)).await? {
            if eval.can_board(viewer, "board.view", BoardId(topic.board_id))
                && topic.deleted_at.is_none()
                && topic.is_approved
            {
                let after = PostId(q.last_post_id.unwrap_or(0).max(0));
                let (missed, latest_author, latest_post_id) =
                    ForumRepo::summarize_topic_posts_after(&state.pool, TopicId(tid_raw), after)
                        .await?;
                Some(serde_json::json!({
                    "topic_id": tid_raw,
                    "missed_replies": missed,
                    "latest_author": latest_author,
                    "latest_post_id": latest_post_id,
                    "is_locked": topic.is_locked,
                }))
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let pm_info = if let (Some(sess), Some(cid)) = (&auth.session, q.pm_id.filter(|&id| id > 0)) {
        if PmRepo::get_conversation_for_user(&state.pool, cid, sess.user.user_id())
            .await?
            .is_some()
        {
            let after_id = q.last_pm_id.unwrap_or(0).max(0);
            let msgs =
                PmRepo::list_messages_for_user(&state.pool, cid, sess.user.user_id()).await?;
            let missed: i64 = msgs.iter().filter(|m| m.id > after_id).count() as i64;
            Some(serde_json::json!({
                "conversation_id": cid,
                "missed_messages": missed,
            }))
        } else {
            None
        }
    } else {
        None
    };

    let mut payload = serde_json::json!({
        "ok": true,
        "live_enabled": ctx.settings.live_updates_enabled,
        "unread_badge": ctx.unread_badge,
        "unread_pms_badge": ctx.unread_pms_badge,
        "unread_notifs_badge": ctx.unread_notifs_badge,
        "topic": topic_info,
        "pm": pm_info,
    });
    if viewer_is_staff && ctx.settings.live_updates_mod_badge {
        payload["mod_queue_badge"] = serde_json::Value::String(ctx.mod_queue_badge);
    }

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok((StatusCode::OK, headers, Json(payload)).into_response())
}

/// Refreshes a single post body & edit metadata after a live `post_edited` / `post_restored` event (`BP-033`).
pub async fn post_fragment_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(post_id_raw): Path<i64>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let viewer = auth.session.as_ref().map(|s| &s.identity);

    let Some(post) = ForumRepo::get_post(&state.pool, PostId(post_id_raw)).await? else {
        return Err(WebError::NotFound("Post not found".to_string()));
    };
    let bid = BoardId(post.board_id);
    if !eval.can_board(viewer, "board.view", bid) {
        return Err(WebError::NotFound("Post not found".to_string()));
    }
    let can_mod_delete = eval.can_board(viewer, "mod.delete_any", bid);
    let is_deleted = post.deleted_at.is_some();
    if is_deleted && !can_mod_delete {
        return Ok(Json(serde_json::json!({
            "ok": true,
            "post_id": post.id,
            "is_deleted": true,
            "body_html": "",
        }))
        .into_response());
    }
    if !post.is_approved && !eval.can_board(viewer, "mod.approve_posts", bid) {
        return Err(WebError::NotFound("Post not found".to_string()));
    }

    let mut bodies = vec![post.body_html_cache.clone()];
    crate::v156_handlers::apply_mirrored_images_to_bodies(
        &state,
        ctx.settings.mirror_external_images,
        &mut bodies,
    )
    .await;
    let edited_label = post.edited_at.map(|ts| fmt_time(ts).1);

    Ok(Json(serde_json::json!({
        "ok": true,
        "post_id": post.id,
        "is_deleted": is_deleted,
        "body_html": bodies.pop().unwrap_or_default(),
        "edited_label": edited_label,
        "edit_reason": post.edit_reason,
    }))
    .into_response())
}

/// Returns newly received messages in a PM conversation strictly newer than `last_msg_id` (`BP-035`).
/// Enforces authentication, `pm.use`, conversation participation, and `joined_at_pm_id` fences.
pub async fn pm_messages_after_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path((conversation_id, last_msg_id)): Path<(i64, i64)>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.evaluator().can_global(Some(&sess.identity), "pm.use") {
        return Err(WebError::Forbidden(
            "Private messaging is disabled for your account.".to_string(),
        ));
    }
    if PmRepo::get_conversation_for_user(&state.pool, conversation_id, sess.user.user_id())
        .await?
        .is_none()
    {
        return Err(WebError::NotFound("Conversation not found".to_string()));
    }

    let all_msgs =
        PmRepo::list_messages_for_user(&state.pool, conversation_id, sess.user.user_id()).await?;
    let newer: Vec<_> = all_msgs
        .into_iter()
        .filter(|m| m.id > last_msg_id.max(0))
        .collect();
    if let Some(last) = newer.last() {
        let _ = PmRepo::mark_conversation_read(
            &state.pool,
            conversation_id,
            sess.user.user_id(),
            last.id,
        )
        .await;
    }

    let max_id = newer.last().map_or(last_msg_id, |m| m.id);
    let msg_vms: Vec<serde_json::Value> = newer
        .into_iter()
        .map(|m| {
            let (created_iso, created_label) = fmt_time(m.created_at);
            serde_json::json!({
                "id": m.id,
                "sender_name": m.sender_name_snapshot,
                "sender_url": m.sender_id.map(|uid| state.urls.url_for(&resource_path("users", uid, ""))),
                "sender_group": m.sender_group_name,
                "body_html": m.body_html_cache,
                "created_iso": created_iso,
                "created_label": created_label,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let count = msg_vms.len();
    let html = state.themes.load().render(
        &tid,
        "partials/pm_messages_fragment.html",
        serde_json::json!({
            "conversation_id": conversation_id,
            "csrf_token": sess.csrf_token,
            "messages": msg_vms,
        }),
    )?;

    let pm_cnt = PmRepo::unread_pm_count(&state.pool, sess.user.user_id()).await?;
    let unread_pms_badge = if pm_cnt >= 100 {
        "99+".to_string()
    } else {
        pm_cnt.to_string()
    };

    Ok(Json(serde_json::json!({
        "ok": true,
        "count": count,
        "last_msg_id": max_id,
        "messages_html": html,
        "unread_pms_badge": unread_pms_badge,
    }))
    .into_response())
}

/// Returns refreshed HTML partial for Board Index Users Online or Board/Topic Users Viewing strip (`BP-036`).
/// Because `/api/*` is excluded from `is_trackable_nav` in `auth_middleware.rs`, polling this
/// endpoint never extends an idle viewer's `last_seen_at`.
pub async fn presence_panel_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<PresencePanelQuery>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.settings.live_updates_enabled || !ctx.settings.live_updates_presence_refresh {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let show_stats = auth.session.is_some()
        || (ctx.settings.allow_guest_access && !ctx.settings.hide_stats_from_guests);
    if !show_stats {
        return Err(WebError::Forbidden("Presence hidden".to_string()));
    }

    let eval = ctx.evaluator();
    let viewer = auth.session.as_ref().map(|s| &s.identity);
    let viewer_is_staff = auth
        .session
        .as_ref()
        .is_some_and(|s| s.identity.is_staff || s.identity.is_admin);
    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let scope = q.scope.as_deref().unwrap_or("index");

    let html = match scope {
        "index" => {
            let snap = PresenceRepo::load_online_snapshot(
                &state.pool,
                viewer_is_staff,
                ctx.settings.guest_display_mode,
                ONLINE_WINDOW_MINUTES,
            )
            .await?;
            let online_vm = crate::plugin_handlers::build_online_snapshot_vm(
                &state,
                &snap,
                &ctx.settings,
                viewer_is_staff,
            );
            state.themes.load().render(
                &tid,
                "partials/online_index_box.html",
                serde_json::json!({
                    "viewer_is_staff": viewer_is_staff,
                    "online": online_vm,
                }),
            )?
        }
        "board" => {
            let Some(bid_raw) = q.id.filter(|&id| id > 0) else {
                return Err(WebError::BadRequest("Missing board id".to_string()));
            };
            let bid = BoardId(bid_raw);
            if !eval.can_board(viewer, "board.view", bid) {
                return Err(WebError::NotFound("Board not found".to_string()));
            }
            let snap = PresenceRepo::load_scope_viewers(
                &state.pool,
                Some(bid),
                None,
                viewer_is_staff,
                ctx.settings.guest_display_mode,
                ONLINE_WINDOW_MINUTES,
            )
            .await?;
            let viewers_vm =
                crate::forum_handlers::scope_viewers_to_json(&state.urls, &snap, &ctx.settings);
            state.themes.load().render(
                &tid,
                "partials/viewers_strip_body.html",
                serde_json::json!({
                    "scope_label": "Viewing this board",
                    "viewer_is_staff": viewer_is_staff,
                    "viewers": viewers_vm,
                }),
            )?
        }
        "topic" => {
            let Some(tid_raw) = q.id.filter(|&id| id > 0) else {
                return Err(WebError::BadRequest("Missing topic id".to_string()));
            };
            let Some(topic) = ForumRepo::get_topic(&state.pool, TopicId(tid_raw)).await? else {
                return Err(WebError::NotFound("Topic not found".to_string()));
            };
            if !eval.can_board(viewer, "board.view", BoardId(topic.board_id)) {
                return Err(WebError::NotFound("Topic not found".to_string()));
            }
            let snap = PresenceRepo::load_scope_viewers(
                &state.pool,
                None,
                Some(TopicId(tid_raw)),
                viewer_is_staff,
                ctx.settings.guest_display_mode,
                ONLINE_WINDOW_MINUTES,
            )
            .await?;
            let viewers_vm =
                crate::forum_handlers::scope_viewers_to_json(&state.urls, &snap, &ctx.settings);
            state.themes.load().render(
                &tid,
                "partials/viewers_strip_body.html",
                serde_json::json!({
                    "scope_label": "Viewing this topic",
                    "viewer_is_staff": viewer_is_staff,
                    "viewers": viewers_vm,
                }),
            )?
        }
        _ => return Err(WebError::BadRequest("Invalid presence scope".to_string())),
    };

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok((StatusCode::OK, headers, Html(html)).into_response())
}
