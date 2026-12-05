//! Legacy SMF URL compatibility middleware (`?topic=...`, `?board=...`, `?action=dlattach`, etc.)
//! honoring `site.base_path`, `site.legacy_base_paths`, and Layer-1 `PrivateForumGuard`.

use axum::body::Body;
use axum::extract::State;
use axum::http::{Method, Request, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use bw_core::types::{BoardId, PostId, TopicId, UserId};
use bw_db::forum::ForumRepo;
use bw_db::users::UserRepo;

use crate::auth_middleware::AuthContext;
use crate::forum_handlers::resource_path;
use crate::state::AppState;
use crate::url::normalize_base_path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacySmfTarget {
    TopicMsg { topic_id: i64, post_id: i64 },
    TopicUnread { topic_id: i64 },
    TopicPage { topic_id: i64, offset: i64 },
    BoardPage { board_id: i64, offset: i64 },
    Attachment { attach_id: i64 },
    Profile { user_id: Option<i64> },
    Unread,
    UnreadReplies,
    Search { query: Option<String> },
    Pm,
    Login,
    Register,
}

/// Parses SMF legacy query strings supporting both `;` and `&` separators.
#[must_use]
pub fn parse_smf_legacy_query(raw_query: &str) -> Option<LegacySmfTarget> {
    let mut topic_val: Option<&str> = None;
    let mut board_val: Option<&str> = None;
    let mut action_val: Option<String> = None;
    let mut attach_id: Option<i64> = None;
    let mut user_id: Option<i64> = None;
    let mut msg_param: Option<i64> = None;
    let mut search_term: Option<String> = None;

    for pair in raw_query.split(['&', ';']) {
        if pair.is_empty() {
            continue;
        }
        let (raw_k, raw_v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = raw_k.trim().to_ascii_lowercase();
        let val = raw_v.trim();
        match key.as_str() {
            "topic" if !val.is_empty() => topic_val = Some(val),
            "board" if !val.is_empty() => board_val = Some(val),
            "action" if !val.is_empty() => action_val = Some(val.to_ascii_lowercase()),
            "attach" => attach_id = val.parse::<i64>().ok().filter(|&id| id > 0),
            "u" => user_id = val.parse::<i64>().ok().filter(|&id| id > 0),
            "msg" => msg_param = val.parse::<i64>().ok().filter(|&id| id > 0),
            "search" => {
                let decoded = decode_query_component(val);
                if !decoded.trim().is_empty() {
                    search_term = Some(decoded);
                }
            }
            _ => {}
        }
    }

    if let Some(action) = action_val.as_deref() {
        match action {
            "dlattach" => {
                if let Some(aid) = attach_id {
                    return Some(LegacySmfTarget::Attachment { attach_id: aid });
                }
            }
            "profile" => return Some(LegacySmfTarget::Profile { user_id }),
            "unread" => return Some(LegacySmfTarget::Unread),
            "unreadreplies" => return Some(LegacySmfTarget::UnreadReplies),
            "search" | "search2" => return Some(LegacySmfTarget::Search { query: search_term }),
            "pm" => return Some(LegacySmfTarget::Pm),
            "login" => return Some(LegacySmfTarget::Login),
            "register" => return Some(LegacySmfTarget::Register),
            _ => {}
        }
    }

    if let Some(t) = topic_val {
        if let Some((tid_str, rest)) = t.split_once('.') {
            let tid = tid_str.parse::<i64>().ok().filter(|&id| id > 0)?;
            let rest_lower = rest.to_ascii_lowercase();
            if let Some(msg_str) = rest_lower.strip_prefix("msg")
                && let Ok(pid) = msg_str.parse::<i64>()
                && pid > 0
            {
                return Some(LegacySmfTarget::TopicMsg {
                    topic_id: tid,
                    post_id: pid,
                });
            }
            if rest_lower == "new" {
                return Some(LegacySmfTarget::TopicUnread { topic_id: tid });
            }
            if let Ok(offset) = rest.parse::<i64>() {
                return Some(LegacySmfTarget::TopicPage {
                    topic_id: tid,
                    offset: offset.max(0),
                });
            }
            return Some(LegacySmfTarget::TopicPage {
                topic_id: tid,
                offset: 0,
            });
        } else if let Ok(tid) = t.parse::<i64>()
            && tid > 0
        {
            if let Some(pid) = msg_param {
                return Some(LegacySmfTarget::TopicMsg {
                    topic_id: tid,
                    post_id: pid,
                });
            }
            return Some(LegacySmfTarget::TopicPage {
                topic_id: tid,
                offset: 0,
            });
        }
    }

    if let Some(b) = board_val {
        if let Some((bid_str, rest)) = b.split_once('.') {
            let bid = bid_str.parse::<i64>().ok().filter(|&id| id > 0)?;
            let offset = rest.parse::<i64>().unwrap_or(0).max(0);
            return Some(LegacySmfTarget::BoardPage {
                board_id: bid,
                offset,
            });
        } else if let Ok(bid) = b.parse::<i64>()
            && bid > 0
        {
            return Some(LegacySmfTarget::BoardPage {
                board_id: bid,
                offset: 0,
            });
        }
    }

    None
}

fn is_legacy_entry_path(uri_path: &str, state: &AppState) -> bool {
    let candidates = std::iter::once(state.urls.base_path.as_str()).chain(
        state.config.site.legacy_base_paths.iter().filter_map(|p| {
            normalize_base_path(p)
                .ok()
                .map(|s| Box::leak(s.into_boxed_str()) as &str)
        }),
    );
    // Avoid heap leaking: check base_path and normalized legacy_base_paths directly.
    let _ = candidates;
    if matches_entry_for_base(uri_path, &state.urls.base_path) {
        return true;
    }
    for raw in &state.config.site.legacy_base_paths {
        if let Ok(norm) = normalize_base_path(raw)
            && matches_entry_for_base(uri_path, &norm)
        {
            return true;
        }
    }
    false
}

fn matches_entry_for_base(uri_path: &str, base: &str) -> bool {
    if base.is_empty() {
        uri_path == "/" || uri_path.eq_ignore_ascii_case("/index.php")
    } else {
        uri_path == base
            || uri_path == format!("{base}/")
            || uri_path.eq_ignore_ascii_case(&format!("{base}/index.php"))
    }
}

pub async fn legacy_smf_redirect_middleware(
    State(state): State<AppState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return next.run(req).await;
    }
    let Some(raw_query) = req.uri().query() else {
        return next.run(req).await;
    };
    if raw_query.is_empty() || !is_legacy_entry_path(req.uri().path(), &state) {
        return next.run(req).await;
    }
    let Some(target) = parse_smf_legacy_query(raw_query) else {
        return next.run(req).await;
    };

    let (status, rel_location) = match target {
        LegacySmfTarget::TopicMsg { topic_id, post_id } => {
            let post_exists = matches!(
                ForumRepo::get_post(&state.pool, PostId(post_id)).await,
                Ok(Some(_))
            );
            if post_exists {
                (StatusCode::MOVED_PERMANENTLY, format!("/posts/{post_id}"))
            } else {
                let target_tid = resolve_merged_topic_id(&state, topic_id).await;
                let path = canonical_topic_path(&state, target_tid, 1).await;
                (StatusCode::MOVED_PERMANENTLY, path)
            }
        }
        LegacySmfTarget::TopicUnread { topic_id } => {
            let target_tid = resolve_merged_topic_id(&state, topic_id).await;
            (StatusCode::FOUND, format!("/topics/{target_tid}/unread"))
        }
        LegacySmfTarget::TopicPage { topic_id, offset } => {
            let target_tid = resolve_merged_topic_id(&state, topic_id).await;
            let per_page = load_per_page(&state).await.0.max(1);
            let page = (offset / per_page) + 1;
            let path = canonical_topic_path(&state, target_tid, page).await;
            (StatusCode::MOVED_PERMANENTLY, path)
        }
        LegacySmfTarget::BoardPage { board_id, offset } => {
            let per_page = load_per_page(&state).await.1.max(1);
            let page = (offset / per_page) + 1;
            let path = canonical_board_path(&state, board_id, page).await;
            (StatusCode::MOVED_PERMANENTLY, path)
        }
        LegacySmfTarget::Attachment { attach_id } => (
            StatusCode::MOVED_PERMANENTLY,
            format!("/attachments/{attach_id}"),
        ),
        LegacySmfTarget::Profile { user_id } => {
            if let Some(uid) = user_id {
                if let Ok(Some(user)) = UserRepo::find_by_id(&state.pool, UserId(uid)).await {
                    (
                        StatusCode::MOVED_PERMANENTLY,
                        resource_path("users", user.id, &user.username),
                    )
                } else {
                    (StatusCode::MOVED_PERMANENTLY, format!("/users/{uid}"))
                }
            } else if let Some(sess) = req
                .extensions()
                .get::<AuthContext>()
                .and_then(|a| a.session.as_ref())
            {
                (
                    StatusCode::FOUND,
                    resource_path("users", sess.user.id, &sess.user.username),
                )
            } else {
                (StatusCode::FOUND, "/login".to_string())
            }
        }
        LegacySmfTarget::Unread => (StatusCode::FOUND, "/unread".to_string()),
        LegacySmfTarget::UnreadReplies => (StatusCode::FOUND, "/unread/replies".to_string()),
        LegacySmfTarget::Search { query } => match query {
            Some(q) => (
                StatusCode::FOUND,
                format!("/search?q={}", pct_encode_query(&q)),
            ),
            None => (StatusCode::FOUND, "/search".to_string()),
        },
        LegacySmfTarget::Pm => (StatusCode::FOUND, "/messages".to_string()),
        LegacySmfTarget::Login => (StatusCode::FOUND, "/login".to_string()),
        LegacySmfTarget::Register => (StatusCode::FOUND, "/register".to_string()),
    };

    let full_url = state.urls.url_for(&rel_location);
    (status, [(header::LOCATION, full_url)]).into_response()
}

async fn resolve_merged_topic_id(state: &AppState, raw_tid: i64) -> i64 {
    sqlx::query_scalar::<_, i64>(
        "SELECT target_id FROM legacy_id_map WHERE source_kind = 'merged_topic' AND legacy_id = $1",
    )
    .bind(raw_tid)
    .fetch_optional(&state.pool)
    .await
    .ok()
    .flatten()
    .unwrap_or(raw_tid)
}

async fn load_per_page(state: &AppState) -> (i64, i64) {
    if let Ok((settings, _)) = state.load_site_metadata().await {
        (
            i64::from(settings.posts_per_page.max(1)),
            i64::from(settings.topics_per_page.max(1)),
        )
    } else {
        (20, 25)
    }
}

async fn canonical_topic_path(state: &AppState, topic_id: i64, page: i64) -> String {
    let base = match ForumRepo::get_topic(&state.pool, TopicId(topic_id)).await {
        Ok(Some(t)) => resource_path("topics", t.id, &t.slug),
        _ => format!("/topics/{topic_id}"),
    };
    if page > 1 {
        format!("{base}?page={page}")
    } else {
        base
    }
}

async fn canonical_board_path(state: &AppState, board_id: i64, page: i64) -> String {
    let base = match ForumRepo::get_board(&state.pool, BoardId(board_id)).await {
        Ok(Some(b)) => resource_path("boards", b.id, &b.slug),
        _ => format!("/boards/{board_id}"),
    };
    if page > 1 {
        format!("{base}?page={page}")
    } else {
        base
    }
}

fn decode_query_component(raw: &str) -> String {
    let plus_spaces = raw.replace('+', " ");
    let bytes = plus_spaces.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn pct_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}
