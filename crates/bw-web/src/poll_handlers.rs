//! Interactive poll voting HTTP handler (`POST /polls/{id}/vote`).

use axum::body::Bytes;
use axum::extract::{Extension, Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use bw_core::types::BoardId;
use bw_db::polls::PollRepo;

use crate::auth_middleware::{AuthContext, verify_csrf};
use crate::error::WebError;
use crate::forum_handlers::{load_viewer_context, resource_path};
use crate::state::AppState;

pub async fn poll_vote_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(poll_id): Path<i64>,
    body: Bytes,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Sign in to vote in polls.".to_string(),
        ));
    };

    let mut csrf: Option<String> = None;
    let mut choice_ids: Vec<i64> = Vec::new();
    for (k, v) in url::form_urlencoded::parse(&body) {
        if k == "_csrf" {
            csrf = Some(v.into_owned());
        } else if k == "choice_id"
            && let Ok(id) = v.parse::<i64>()
        {
            choice_ids.push(id);
        }
    }
    verify_csrf(&state, &headers, sess, csrf.as_deref())?;

    let ctx = load_viewer_context(&state, &auth).await?;
    let Some(view) =
        PollRepo::get_poll_view(&state.pool, poll_id, Some(sess.user.user_id())).await?
    else {
        return Err(WebError::NotFound("Poll not found".to_string()));
    };

    let (Some(topic_id), Some(board_id)) = (view.topic_id, view.board_id) else {
        return Err(WebError::NotFound("Poll topic not found".to_string()));
    };

    let eval = ctx.evaluator();
    let bid = BoardId(board_id);
    if !eval.can_board(Some(&sess.identity), "board.view", bid) {
        return Err(WebError::NotFound("Poll not found".to_string()));
    }
    if !eval.can_board(Some(&sess.identity), "poll.vote", bid) {
        return Err(WebError::Forbidden(
            "You do not have permission to vote in this poll.".to_string(),
        ));
    }

    PollRepo::cast_vote(&state.pool, poll_id, sess.user.user_id(), &choice_ids).await?;

    let slug = view.topic_slug.as_deref().unwrap_or("");
    Ok(Redirect::to(&state.urls.url_for(&resource_path("topics", topic_id, slug))).into_response())
}
