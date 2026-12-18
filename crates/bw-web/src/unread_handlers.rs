//! Cutoff-safe unread views (`/unread`, `/unread/replies`, `/topics/{id}/unread`, `POST /mark-read`).

use axum::Form;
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

    let page_cutoff_post_id = topics
        .iter()
        .filter_map(|t| t.last_post_id)
        .max()
        .unwrap_or(0);
    let topic_vms: Vec<serde_json::Value> = topics
        .into_iter()
        .map(|t| {
            serde_json::json!({
                "id": t.id,
                "title": t.title,
                "url": state.urls.url_for(&resource_path("topics", t.id, &t.slug)),
                "unread_url": state.urls.url_for(&format!("/topics/{}/unread", t.id)),
                "reply_count": t.reply_count,
                "view_count": t.view_count,
                "last_post_label": fmt_time(t.last_post_at).1,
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
            "unread_badge": ctx.unread_badge,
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

    match form.scope.trim() {
        "all" => {
            ReadStateRepo::mark_all_read(&state.pool, sess.user.user_id(), cutoff).await?;
            Ok(Redirect::to(&state.urls.url_for("/")).into_response())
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
            Ok(
                Redirect::to(&state.urls.url_for(&resource_path("boards", bid, "")))
                    .into_response(),
            )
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
            Ok(Redirect::to(&state.urls.url_for("/unread")).into_response())
        }
        _ => Err(WebError::BadRequest("Invalid mark-read scope".to_string())),
    }
}
