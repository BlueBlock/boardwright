//! Cutoff-safe unread views (`/unread`, `/unread/replies`, `/topics/{id}/unread`, `POST /mark-read`).

use axum::Form;
use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use bw_core::types::{BoardId, PostId, TopicId};
use bw_db::forum::ForumRepo;
use bw_db::read_state::ReadStateRepo;
use serde::Deserialize;

use crate::auth_middleware::{AuthContext, verify_csrf};
use crate::error::WebError;
use crate::forum_handlers::{
    PageQuery, SiteChrome, fmt_time, load_viewer_context, parse_page_num, resolve_page_theme,
    resource_path,
};
use crate::security_headers::CspNonce;
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct MarkReadForm {
    _csrf: Option<String>,
    scope: String,
    cutoff_post_id: i64,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    board_id: Option<i64>,
    topic_ids: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MarkUnreadFromHereForm {
    _csrf: Option<String>,
    post_id: i64,
}

#[must_use]
pub fn format_unread_count_label(count: i64) -> String {
    if count <= 0 {
        String::new()
    } else if count >= 100 {
        "99+".to_string()
    } else {
        count.to_string()
    }
}

pub async fn unread_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<PageQuery>,
) -> Result<Response, WebError> {
    render_unread_list(state, nonce, auth, q, false).await
}

pub async fn unread_replies_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<PageQuery>,
) -> Result<Response, WebError> {
    render_unread_list(state, nonce, auth, q, true).await
}

async fn render_unread_list(
    state: AppState,
    nonce: CspNonce,
    auth: AuthContext,
    q: PageQuery,
    replies_only: bool,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok((
            StatusCode::FOUND,
            [(header::LOCATION, state.urls.url_for("/login"))],
        )
            .into_response());
    };

    let ctx = load_viewer_context(&state, &auth).await?;
    let page = parse_page_num(q.page.as_deref());
    let per_page = i64::from(ctx.settings.topics_per_page);
    let offset = (page - 1) * per_page;

    let topics = if replies_only {
        ReadStateRepo::unread_replies_topics(
            &state.pool,
            sess.user.user_id(),
            sess.user.read_cutoff(),
            &ctx.allowed_boards,
            per_page,
            offset,
        )
        .await?
    } else {
        ReadStateRepo::unread_topics(
            &state.pool,
            sess.user.user_id(),
            sess.user.read_cutoff(),
            &ctx.allowed_boards,
            per_page,
            offset,
        )
        .await?
    };

    let topic_ids: Vec<TopicId> = topics.iter().map(|t| TopicId(t.id)).collect();
    let unread_counts = ReadStateRepo::topic_unread_counts(
        &state.pool,
        sess.user.user_id(),
        sess.user.read_cutoff(),
        &topic_ids,
    )
    .await?;

    let page_cutoff_post_id = topics
        .iter()
        .filter_map(|t| t.last_post_id)
        .max()
        .unwrap_or(0);
    let topic_vms: Vec<serde_json::Value> = topics
        .into_iter()
        .map(|t| {
            let unread_count = unread_counts.get(&TopicId(t.id)).copied().unwrap_or(1);
            let (last_post_iso, last_post_label) = fmt_time(t.last_post_at);
            serde_json::json!({
                "id": t.id,
                "board_id": t.board_id,
                "title": t.title,
                "url": state.urls.url_for(&resource_path("topics", t.id, &t.slug)),
                "unread_url": state.urls.url_for(&format!("/topics/{}/unread", t.id)),
                "last_post_id": t.last_post_id.unwrap_or(0),
                "unread_count": unread_count,
                "unread_count_label": format_unread_count_label(unread_count),
                "reply_count": t.reply_count,
                "view_count": t.view_count,
                "last_post_iso": last_post_iso,
                "last_post_label": last_post_label,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let title = if replies_only {
        "Unread Replies"
    } else {
        "Unread Topics"
    };

    let html = state.themes.load().render(
        &tid,
        "pages/unread.html",
        serde_json::json!({
            "site": SiteChrome {
                name: ctx.settings.site_name,
                tagline: title.to_string(),
            },
            "theme": theme,
            "page_title": title,
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "viewer_is_staff": sess.identity.is_staff || sess.identity.is_admin,
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "topics": topic_vms,
            "page_cutoff_post_id": page_cutoff_post_id,
        }),
    )?;

    Ok(Html(html).into_response())
}

pub async fn topic_unread_jump_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(topic_id): Path<i64>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok((
            StatusCode::FOUND,
            [(header::LOCATION, state.urls.url_for("/login"))],
        )
            .into_response());
    };

    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let Some(topic) = ForumRepo::get_topic(&state.pool, TopicId(topic_id)).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    if !eval.can_board(Some(&sess.identity), "board.view", BoardId(topic.board_id)) {
        return Err(WebError::NotFound("Topic not found".to_string()));
    }

    let eff_ppp = crate::forum_handlers::effective_posts_per_page(&auth, &ctx.settings);
    let loc = ReadStateRepo::first_unread_post_location(
        &state.pool,
        sess.user.user_id(),
        TopicId(topic_id),
        eff_ppp,
    )
    .await?;

    let base_url = state
        .urls
        .url_for(&resource_path("topics", topic.id, &topic.slug));
    let target = match loc {
        Some(found) => {
            if found.page > 1 {
                format!("{base_url}?page={}#post-{}", found.page, found.post_id)
            } else {
                format!("{base_url}#post-{}", found.post_id)
            }
        }
        None => match topic.last_post_id {
            Some(lpid) => format!("{base_url}#post-{lpid}"),
            None => base_url,
        },
    };

    Ok((StatusCode::FOUND, [(header::LOCATION, target)]).into_response())
}

pub async fn mark_read_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Form(form): Form<MarkReadForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let cutoff = PostId(form.cutoff_post_id);

    let wants_json = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("application/json"));

    let redirect_target = match form.scope.trim() {
        "all" => {
            ReadStateRepo::mark_all_read(&state.pool, sess.user.user_id(), cutoff).await?;
            state.urls.url_for("/")
        }
        "board" => {
            let Some(bid) = form.board_id else {
                return Err(WebError::BadRequest("Missing board_id".to_string()));
            };
            let board_id = BoardId(bid);
            if !eval.can_board(Some(&sess.identity), "board.view", board_id) {
                return Err(WebError::Forbidden("Board access denied".to_string()));
            }
            ReadStateRepo::mark_boards_read(&state.pool, sess.user.user_id(), &[board_id], cutoff)
                .await?;
            state.urls.url_for(&resource_path("boards", bid, ""))
        }
        "topics" => {
            let mut items = Vec::new();
            if let Some(raw_ids) = form.topic_ids {
                for part in raw_ids.split(',') {
                    if let Ok(tid) = part.trim().parse::<i64>()
                        && let Some(t) = ForumRepo::get_topic(&state.pool, TopicId(tid)).await?
                        && eval.can_board(Some(&sess.identity), "board.view", BoardId(t.board_id))
                    {
                        items.push((TopicId(tid), cutoff));
                    }
                }
            }
            ReadStateRepo::mark_topics_read(&state.pool, sess.user.user_id(), &items).await?;
            state.urls.url_for("/unread")
        }
        _ => return Err(WebError::BadRequest("Invalid mark-read scope".to_string())),
    };

    if wants_json {
        let updated_cutoff = if form.scope.trim() == "all" {
            bw_db::users::UserRepo::find_by_id(&state.pool, sess.user.user_id())
                .await?
                .map_or_else(|| sess.user.read_cutoff(), |u| u.read_cutoff())
        } else {
            sess.user.read_cutoff()
        };
        let unread_cnt = ReadStateRepo::unread_badge_count(
            &state.pool,
            sess.user.user_id(),
            updated_cutoff,
            &ctx.allowed_boards,
        )
        .await?;
        let unread_badge = if unread_cnt >= 100 {
            "99+".to_string()
        } else {
            unread_cnt.to_string()
        };
        return Ok(Json(serde_json::json!({
            "ok": true,
            "scope": form.scope.trim(),
            "unread_badge": unread_badge,
            "redirect": redirect_target,
        }))
        .into_response());
    }

    Ok(Redirect::to(&redirect_target).into_response())
}

/// Deliberate user-initiated "Mark unread from here" action (`POST /topics/{topic_id}/mark-unread`, `BP-025`).
pub async fn topic_mark_unread_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(topic_id): Path<i64>,
    Form(form): Form<MarkUnreadFromHereForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let tid = TopicId(topic_id);
    let Some(topic) = ForumRepo::get_topic(&state.pool, tid).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    let bid = BoardId(topic.board_id);
    if !eval.can_board(Some(&sess.identity), "board.view", bid)
        || topic.deleted_at.is_some()
        || !topic.is_approved
    {
        return Err(WebError::NotFound("Topic not found".to_string()));
    }

    let Some(post) = ForumRepo::get_post(&state.pool, PostId(form.post_id)).await? else {
        return Err(WebError::NotFound("Post not found".to_string()));
    };
    if post.topic_id != topic.id || post.deleted_at.is_some() || !post.is_approved {
        return Err(WebError::NotFound("Post not found".to_string()));
    }

    let res = ReadStateRepo::mark_topic_unread_from_post(
        &state.pool,
        sess.user.user_id(),
        bid,
        tid,
        PostId(post.id),
    )
    .await?;

    let board = ForumRepo::get_board(&state.pool, bid).await?;
    let board_url = match board {
        Some(b) => state.urls.url_for(&resource_path("boards", b.id, &b.slug)),
        None => state.urls.url_for("/"),
    };

    let message = if res.clamped_by_cutoff {
        "Read pointer rolled back for this topic, but a newer global \"Mark All Read\" or \"Mark Board Read\" cutoff supersedes this post."
            .to_string()
    } else {
        "Marked unread from this post.".to_string()
    };

    let wants_json = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("application/json"));
    if wants_json {
        let unread_cnt = ReadStateRepo::unread_badge_count(
            &state.pool,
            sess.user.user_id(),
            sess.user.read_cutoff(),
            &ctx.allowed_boards,
        )
        .await?;
        let unread_badge = if unread_cnt >= 100 {
            "99+".to_string()
        } else {
            unread_cnt.to_string()
        };
        return Ok(Json(serde_json::json!({
            "ok": true,
            "topic_id": topic.id,
            "post_id": post.id,
            "preceding_post_id": res.preceding_post_id,
            "clamped_by_cutoff": res.clamped_by_cutoff,
            "message": message,
            "board_url": board_url,
            "unread_badge": unread_badge,
        }))
        .into_response());
    }

    Ok(Redirect::to(&board_url).into_response())
}
