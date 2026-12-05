//! RSS 2.0 and Atom 1.0 syndication feeds (`/feed`, `/boards/{id}/feed`, `/topics/{id}/feed`)
//! with revocable permission-scoped per-user tokens (`?token=...`) respecting `allow_guest_access`.

use std::fmt::Write as _;

use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bw_core::rbac::{PermissionEvaluator, ViewerIdentity};
use bw_core::types::{AccountStatus, BoardId, TopicId};
use bw_db::forum::{ForumRepo, RecentPostRecord};
use bw_db::rbac::RbacRepo;
use bw_db::social::FeedTokenRepo;
use serde::Deserialize;

use crate::auth_middleware::AuthContext;
use crate::error::WebError;
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct FeedQuery {
    pub token: Option<String>,
    pub format: Option<String>,
}

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

async fn resolve_feed_viewer(
    state: &AppState,
    auth: &AuthContext,
    token_param: Option<&str>,
) -> Result<
    (
        Option<ViewerIdentity>,
        bw_core::rbac::PermissionSnapshot,
        String,
    ),
    WebError,
> {
    let (settings, mut snapshot) = state.load_site_metadata().await?;
    let allow_guests = state
        .allow_guest_access
        .load(std::sync::atomic::Ordering::Relaxed);
    snapshot.allow_guest_access = allow_guests;

    if let Some(raw_token) = token_param {
        let Some(user) = FeedTokenRepo::resolve_user_by_token(&state.pool, raw_token).await? else {
            return Err(WebError::Unauthorized("Invalid feed token.".to_string()));
        };
        let identity = RbacRepo::load_viewer_identity(&state.pool, user.user_id()).await?;
        let Some(id) = identity else {
            return Err(WebError::Unauthorized("Invalid feed account.".to_string()));
        };
        if id.status != AccountStatus::Active || id.has_full_ban {
            return Err(WebError::Unauthorized(
                "Feed account is inactive.".to_string(),
            ));
        }
        return Ok((Some(id), snapshot, settings.site_name));
    }

    if let Some(ref sess) = auth.session {
        return Ok((Some(sess.identity.clone()), snapshot, settings.site_name));
    }

    if !allow_guests {
        return Err(WebError::Unauthorized(
            "Authentication or feed token required.".to_string(),
        ));
    }

    Ok((None, snapshot, settings.site_name))
}

fn build_feed_response(
    state: &AppState,
    site_name: &str,
    title: &str,
    self_path: &str,
    posts: &[RecentPostRecord],
    is_rss: bool,
) -> Response {
    let base_url = state.urls.public_url.trim_end_matches('/');
    let self_url = format!("{base_url}{}", state.urls.url_for(self_path));
    let mut xml = String::new();

    if is_rss {
        xml.push_str(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rss version=\"2.0\">\n<channel>\n",
        );
        let _ = writeln!(xml, "  <title>{}</title>", xml_escape(title));
        let _ = writeln!(xml, "  <link>{}</link>", xml_escape(&self_url));
        let _ = writeln!(
            xml,
            "  <description>{} Recent Posts</description>",
            xml_escape(site_name)
        );
        for p in posts {
            let link = format!(
                "{base_url}{}",
                state.urls.url_for(&format!("/posts/{}", p.post_id))
            );
            xml.push_str("  <item>\n");
            let _ = writeln!(xml, "    <title>{}</title>", xml_escape(&p.topic_title));
            let _ = writeln!(xml, "    <link>{}</link>", xml_escape(&link));
            let _ = writeln!(
                xml,
                "    <guid isPermaLink=\"true\">{}</guid>",
                xml_escape(&link)
            );
            let _ = writeln!(
                xml,
                "    <pubDate>{}</pubDate>",
                xml_escape(&p.created_at.to_rfc2822())
            );
            let _ = writeln!(
                xml,
                "    <author>{}</author>",
                xml_escape(&p.author_name_snapshot)
            );
            let _ = writeln!(
                xml,
                "    <description>{}</description>",
                xml_escape(&p.body_html_cache)
            );
            xml.push_str("  </item>\n");
        }
        xml.push_str("</channel>\n</rss>\n");
    } else {
        xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<feed xmlns=\"http://www.w3.org/2005/Atom\">\n");
        let _ = writeln!(xml, "  <title>{}</title>", xml_escape(title));
        let _ = writeln!(xml, "  <id>{}</id>", xml_escape(&self_url));
        let _ = writeln!(
            xml,
            "  <link href=\"{}\" rel=\"self\"/>",
            xml_escape(&self_url)
        );
        let updated = posts.first().map_or_else(
            || chrono::Utc::now().to_rfc3339(),
            |p| p.created_at.to_rfc3339(),
        );
        let _ = writeln!(xml, "  <updated>{}</updated>", xml_escape(&updated));
        for p in posts {
            let link = format!(
                "{base_url}{}",
                state.urls.url_for(&format!("/posts/{}", p.post_id))
            );
            xml.push_str("  <entry>\n");
            let _ = writeln!(xml, "    <id>{}</id>", xml_escape(&link));
            let _ = writeln!(xml, "    <title>{}</title>", xml_escape(&p.topic_title));
            let _ = writeln!(xml, "    <link href=\"{}\"/>", xml_escape(&link));
            let _ = writeln!(
                xml,
                "    <updated>{}</updated>",
                xml_escape(&p.created_at.to_rfc3339())
            );
            let _ = writeln!(
                xml,
                "    <author><name>{}</name></author>",
                xml_escape(&p.author_name_snapshot)
            );
            let _ = writeln!(
                xml,
                "    <content type=\"html\">{}</content>",
                xml_escape(&p.body_html_cache)
            );
            xml.push_str("  </entry>\n");
        }
        xml.push_str("</feed>\n");
    }

    let ctype = if is_rss {
        "application/rss+xml; charset=utf-8"
    } else {
        "application/atom+xml; charset=utf-8"
    };
    let mut res = (StatusCode::OK, xml).into_response();
    if let Ok(hv) = HeaderValue::from_str(ctype) {
        res.headers_mut().insert(header::CONTENT_TYPE, hv);
    }
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    res
}

pub async fn global_feed_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<FeedQuery>,
) -> Result<Response, WebError> {
    let (viewer, snapshot, site_name) =
        resolve_feed_viewer(&state, &auth, q.token.as_deref()).await?;
    let eval = PermissionEvaluator::new(&snapshot);
    let allowed = eval.allowed_boards(viewer.as_ref());
    let posts = ForumRepo::list_recent_posts(&state.pool, &allowed, 30, 0).await?;
    let is_rss = q.format.as_deref() == Some("rss");
    Ok(build_feed_response(
        &state,
        &site_name,
        &format!("{site_name} — Recent Posts"),
        "/feed",
        &posts,
        is_rss,
    ))
}

pub async fn board_feed_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(board_id): Path<i64>,
    Query(q): Query<FeedQuery>,
) -> Result<Response, WebError> {
    let (viewer, snapshot, site_name) =
        resolve_feed_viewer(&state, &auth, q.token.as_deref()).await?;
    let eval = PermissionEvaluator::new(&snapshot);
    let bid = BoardId(board_id);
    if !eval.can_board(viewer.as_ref(), "board.view", bid) {
        return Err(WebError::NotFound("Board not found".to_string()));
    }
    let Some(board) = ForumRepo::get_board(&state.pool, bid).await? else {
        return Err(WebError::NotFound("Board not found".to_string()));
    };
    let posts = ForumRepo::list_recent_posts(&state.pool, &[bid], 30, 0).await?;
    let is_rss = q.format.as_deref() == Some("rss");
    Ok(build_feed_response(
        &state,
        &site_name,
        &format!("{} — {site_name}", board.name),
        &format!("/boards/{board_id}/feed"),
        &posts,
        is_rss,
    ))
}

pub async fn topic_feed_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(topic_id): Path<i64>,
    Query(q): Query<FeedQuery>,
) -> Result<Response, WebError> {
    let (viewer, snapshot, site_name) =
        resolve_feed_viewer(&state, &auth, q.token.as_deref()).await?;
    let eval = PermissionEvaluator::new(&snapshot);
    let tid = TopicId(topic_id);
    let Some(topic) = ForumRepo::get_topic(&state.pool, tid).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    if topic.deleted_at.is_some()
        || !topic.is_approved
        || !eval.can_board(viewer.as_ref(), "board.view", BoardId(topic.board_id))
    {
        return Err(WebError::NotFound("Topic not found".to_string()));
    }
    let posts = ForumRepo::list_topic_recent_posts(&state.pool, tid, 30).await?;
    let is_rss = q.format.as_deref() == Some("rss");
    Ok(build_feed_response(
        &state,
        &site_name,
        &format!("{} — {site_name}", topic.title),
        &format!("/topics/{topic_id}/feed"),
        &posts,
        is_rss,
    ))
}
