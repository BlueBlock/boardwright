//! Batch B (v1.5.3) HTTP handlers:
//! - Per-Board 1-5 Star Topic Rating Bar (`BP-009`)
//! - Admin Emergency Clear for Per-User Login IP Allowlist (`BP-010`)
//! - Privacy-First Opt-In Composer GIF / Sticker Picker (`BP-011`)

use std::io::{Cursor, Read as _};
use std::sync::atomic::Ordering;

use axum::extract::{Extension, Multipart, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Json, Redirect, Response};
use bw_core::media::strip_image_metadata;
use bw_core::types::{BoardId, TopicId, UserId};
use bw_db::forum::ForumRepo;
use bw_db::moderation::AuditRepo;
use bw_db::settings::SettingsRepo;
use bw_db::v15::{IpAllowlistRepo, LocalGifRepo, TopicRatingRepo};
use serde::Deserialize;
use sqlx::types::ipnetwork::IpNetwork;
use zip::ZipArchive;

use crate::auth_middleware::{AuthContext, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::error::WebError;
use crate::forum_handlers::{load_viewer_context, resource_path};
use crate::state::AppState;
use crate::url::slugify;

#[derive(Debug, Deserialize)]
pub struct TopicRateForm {
    pub _csrf: Option<String>,
    pub rating: i16,
}

#[derive(Debug, Deserialize)]
pub struct BoardRatingsForm {
    pub _csrf: Option<String>,
    pub enable_topic_ratings: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CsrfOnlyForm {
    pub _csrf: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct GifSearchQuery {
    pub q: Option<String>,
}

/// Rates a topic 1..=5 stars (or clears the rating with `rating = 0`) when the parent board
/// has `enable_topic_ratings = TRUE`.
pub async fn topic_rate_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(topic_id): Path<i64>,
    axum::Form(form): axum::Form<TopicRateForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.settings.feature_topic_ratings {
        return Err(WebError::NotFound(
            "Topic ratings feature is disabled.".to_string(),
        ));
    }
    let tid = TopicId(topic_id);
    let Some(topic) = ForumRepo::get_topic(&state.pool, tid).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    let bid = BoardId(topic.board_id);
    if !ctx
        .evaluator()
        .can_board(Some(&sess.identity), "board.view", bid)
    {
        return Err(WebError::NotFound("Topic not found".to_string()));
    }
    if !TopicRatingRepo::is_enabled_for_board(&state.pool, bid).await? {
        return Err(WebError::Forbidden(
            "Topic ratings are not enabled for this board.".to_string(),
        ));
    }

    let desired = if form.rating <= 0 {
        None
    } else if (1..=5).contains(&form.rating) {
        Some(form.rating)
    } else {
        return Err(WebError::BadRequest(
            "Rating must be between 1 and 5 (or 0 to clear).".to_string(),
        ));
    };

    let summary =
        TopicRatingRepo::set_or_clear_rating(&state.pool, tid, sess.user.user_id(), desired)
            .await?;

    let wants_json = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("application/json"));
    if wants_json {
        return Ok(Json(serde_json::json!({
            "avg": format!("{:.1}", summary.avg),
            "count": summary.count,
            "user_rating": desired.unwrap_or(0),
        }))
        .into_response());
    }

    let dest = state
        .urls
        .url_for(&resource_path("topics", topic.id, &topic.slug));
    Ok(Redirect::to(&dest).into_response())
}

/// Admin toggle for per-board 1-5 star topic ratings.
pub async fn admin_board_ratings_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(board_id): Path<i64>,
    axum::Form(form): axum::Form<BoardRatingsForm>,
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

    let enabled = form
        .enable_topic_ratings
        .as_deref()
        .is_some_and(|v| !v.is_empty() && v != "0" && v != "false");
    TopicRatingRepo::set_board_enabled(&state.pool, BoardId(board_id), enabled).await?;

    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.board.ratings_toggle",
        "board",
        Some(board_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "enable_topic_ratings": enabled }),
    )
    .await?;

    Ok(Redirect::to(&state.urls.url_for("/admin/boards")).into_response())
}

/// Admin emergency clear of a user's login IP allowlist.
pub async fn admin_user_clear_ip_allowlist_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(target_user_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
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

    IpAllowlistRepo::set_allowed_cidrs(&state.pool, UserId(target_user_id), &[]).await?;
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.user.clear_ip_allowlist",
        "user",
        Some(target_user_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({}),
    )
    .await?;

    Ok(Redirect::to(&state.urls.url_for("/admin/users")).into_response())
}

/// Returns `true` when the composer GIF/Sticker picker should be surfaced (either at least
/// one self-hosted GIF/sticker exists OR an admin explicitly enabled an external provider).
pub async fn gif_picker_enabled(state: &AppState) -> bool {
    let local_count = LocalGifRepo::count_all(&state.pool).await.unwrap_or(0);
    if local_count > 0 {
        return true;
    }
    let (provider, api_key) = load_external_gif_config(state).await;
    provider != "none" && !api_key.is_empty()
}

pub(crate) async fn load_external_gif_config(state: &AppState) -> (String, String) {
    let provider = SettingsRepo::get_raw(&state.pool, "composer.gif_provider")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "none".to_string())
        .trim()
        .to_ascii_lowercase();
    let api_key = SettingsRepo::get_raw(&state.pool, "composer.gif_api_key")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
        .trim()
        .to_string();
    (provider, api_key)
}

/// Admin upload of a self-hosted GIF/WebP/PNG sticker or `.zip` pack (zero external CDN calls).
pub async fn admin_gif_upload_post(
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
    let mut title_field = String::new();
    let mut tags_field = String::new();
    let mut upload_filename = String::new();
    let mut upload_bytes: Option<Vec<u8>> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| WebError::BadRequest(e.to_string()))?
    {
        match field.name() {
            Some("_csrf") => csrf_field = field.text().await.ok(),
            Some("title") => title_field = field.text().await.unwrap_or_default(),
            Some("tags") => tags_field = field.text().await.unwrap_or_default(),
            Some("file") | Some("pack") => {
                upload_filename = field.file_name().unwrap_or("sticker.gif").to_string();
                let data = field
                    .bytes()
                    .await
                    .map_err(|e| WebError::BadRequest(e.to_string()))?;
                if data.len() > 15 * 1024 * 1024 {
                    return Err(WebError::BadRequest(
                        "GIF / pack upload exceeds 15 MiB limit.".to_string(),
                    ));
                }
                upload_bytes = Some(data.to_vec());
            }
            _ => {}
        }
    }

    verify_csrf(&state, &headers, sess, csrf_field.as_deref())?;
    let Some(raw) = upload_bytes else {
        return Err(WebError::BadRequest("Missing GIF or ZIP file.".to_string()));
    };

    let mut imported = 0usize;
    let lower_name = upload_filename.to_ascii_lowercase();
    if lower_name.ends_with(".zip") {
        let mut archive = ZipArchive::new(Cursor::new(raw))
            .map_err(|e| WebError::BadRequest(format!("Invalid zip archive: {e}")))?;
        for i in 0..archive.len().min(100) {
            let mut entry = archive
                .by_index(i)
                .map_err(|e| WebError::BadRequest(e.to_string()))?;
            if entry.is_dir() || entry.size() > 4 * 1024 * 1024 {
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
            let mut buf = Vec::new();
            if entry.read_to_end(&mut buf).is_err() || buf.is_empty() {
                continue;
            }
            if store_single_local_gif(&state, fname, "", &tags_field, &buf)
                .await
                .is_ok()
            {
                imported += 1;
            }
        }
    } else {
        if raw.len() > 4 * 1024 * 1024 {
            return Err(WebError::BadRequest(
                "Single GIF/sticker exceeds 4 MiB limit.".to_string(),
            ));
        }
        store_single_local_gif(&state, &upload_filename, &title_field, &tags_field, &raw).await?;
        imported = 1;
    }

    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.gifs.upload",
        "gif",
        None,
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "imported": imported }),
    )
    .await?;

    Ok(Redirect::to(&state.urls.url_for("/admin/fields")).into_response())
}

async fn store_single_local_gif(
    state: &AppState,
    filename: &str,
    explicit_title: &str,
    tags: &str,
    bytes: &[u8],
) -> Result<(), WebError> {
    let Some(kind) = infer::get(bytes) else {
        return Err(WebError::BadRequest(
            "Unsupported file format; upload GIF, WebP, or PNG.".to_string(),
        ));
    };
    let (mime, ext) = match kind.mime_type() {
        "image/gif" => ("image/gif", "gif"),
        "image/webp" => ("image/webp", "webp"),
        "image/png" => ("image/png", "png"),
        _ => {
            return Err(WebError::BadRequest(
                "Only GIF, WebP, and PNG images are permitted in the GIF library.".to_string(),
            ));
        }
    };

    let stem_raw = filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("sticker")
        .rsplit_once('.')
        .map_or(filename, |(s, _)| s);
    let slug = slugify(if explicit_title.trim().is_empty() {
        stem_raw
    } else {
        explicit_title
    });
    let clean_slug = if slug.is_empty() {
        "sticker".to_string()
    } else {
        slug.chars().take(48).collect()
    };
    let title = if explicit_title.trim().is_empty() {
        stem_raw.trim().chars().take(80).collect::<String>()
    } else {
        explicit_title.trim().chars().take(80).collect::<String>()
    };
    let clean_tags: String = tags.trim().chars().take(160).collect();

    let clean_bytes = strip_image_metadata(mime, bytes);
    let key = format!("gifs/{clean_slug}.{ext}");
    state
        .blob_store
        .put(&key, bytes::Bytes::from(clean_bytes))
        .await
        .map_err(|e| WebError::Internal(e.to_string()))?;

    LocalGifRepo::upsert(&state.pool, &clean_slug, &title, &clean_tags, mime, &key).await?;
    Ok(())
}

/// Admin deletion of a self-hosted GIF/sticker.
pub async fn admin_gif_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(gif_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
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

    if let Some(key) = LocalGifRepo::delete(&state.pool, gif_id).await? {
        let _ = state.blob_store.delete(&key).await;
    }
    Ok(Redirect::to(&state.urls.url_for("/admin/fields")).into_response())
}

/// Serves a self-hosted GIF/sticker stored in `BlobStore`.
pub async fn gif_asset_get(
    State(state): State<AppState>,
    Path(filename): Path<String>,
) -> Result<Response, WebError> {
    if filename.is_empty()
        || filename.len() > 80
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
        || !filename
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(WebError::NotFound("GIF not found".to_string()));
    }

    let Some(rec) = LocalGifRepo::find_by_storage_filename(&state.pool, &filename).await? else {
        return Err(WebError::NotFound("GIF not found".to_string()));
    };
    let Some(bytes) = state
        .blob_store
        .get(&rec.storage_key)
        .await
        .map_err(|e| WebError::Internal(e.to_string()))?
    else {
        return Err(WebError::NotFound("GIF file missing".to_string()));
    };

    let mut headers = HeaderMap::new();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(hv) = HeaderValue::from_str(&rec.mime_type) {
        headers.insert(header::CONTENT_TYPE, hv);
    }
    if state.allow_guest_access.load(Ordering::Relaxed) {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=86400"),
        );
    } else {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
    }
    Ok((StatusCode::OK, headers, bytes).into_response())
}

/// Authenticated composer GIF/Sticker search API.
/// Returns `404` when both the local GIF library is empty and external provider is `none`.
pub async fn gif_search_api_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<GifSearchQuery>,
) -> Result<Response, WebError> {
    if auth.session.is_none() {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    }

    let local_total = LocalGifRepo::count_all(&state.pool).await?;
    let (provider, api_key) = load_external_gif_config(&state).await;
    let ext_enabled = matches!(provider.as_str(), "giphy" | "tenor") && !api_key.is_empty();

    if local_total == 0 && !ext_enabled {
        return Err(WebError::NotFound(
            "GIF picker is not enabled on this forum.".to_string(),
        ));
    }

    let query_text = q.q.as_deref().unwrap_or("").trim();
    let local_rows = LocalGifRepo::list(&state.pool, Some(query_text), 30).await?;
    let mut items: Vec<serde_json::Value> = local_rows
        .into_iter()
        .map(|g| {
            let fname = g.storage_key.strip_prefix("gifs/").unwrap_or(&g.slug);
            let url = state.urls.url_for(&format!("/assets/gifs/{fname}"));
            serde_json::json!({
                "id": format!("local-{}", g.id),
                "title": g.title,
                "preview_url": url,
                "insert_url": url,
                "source": "local",
            })
        })
        .collect();

    if ext_enabled && !query_text.is_empty() {
        let ext_items = fetch_proxied_external_gifs(&provider, &api_key, query_text).await;
        items.extend(ext_items);
    }

    Ok(Json(serde_json::json!({
        "enabled": true,
        "provider": if ext_enabled { provider } else { "local".to_string() },
        "items": items,
    }))
    .into_response())
}

async fn fetch_proxied_external_gifs(
    provider: &str,
    api_key: &str,
    query: &str,
) -> Vec<serde_json::Value> {
    let encoded_q: String = url::form_urlencoded::byte_serialize(query.as_bytes()).collect();
    let encoded_key: String = url::form_urlencoded::byte_serialize(api_key.as_bytes()).collect();

    let url = match provider {
        "giphy" => format!(
            "https://api.giphy.com/v1/gifs/search?api_key={encoded_key}&q={encoded_q}&limit=16&rating=pg-13"
        ),
        "tenor" => format!(
            "https://tenor.googleapis.com/v2/search?key={encoded_key}&q={encoded_q}&limit=16&contentfilter=medium"
        ),
        _ => return Vec::new(),
    };

    let Ok((_, body)) = bw_plugins::embeds::validate_and_fetch_safe_url(&url).await else {
        return Vec::new();
    };
    parse_external_gif_response(provider, &body)
}

#[must_use]
pub fn parse_external_gif_response(provider: &str, raw_json: &str) -> Vec<serde_json::Value> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match provider {
        "giphy" => {
            if let Some(arr) = val.get("data").and_then(serde_json::Value::as_array) {
                for item in arr.iter().take(16) {
                    let id = item
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    let title = item
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("GIF");
                    let preview = item
                        .pointer("/images/fixed_width_small/url")
                        .or_else(|| item.pointer("/images/fixed_width/url"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    let full = item
                        .pointer("/images/downsized_medium/url")
                        .or_else(|| item.pointer("/images/original/url"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or(preview);
                    if full.starts_with("https://") && preview.starts_with("https://") {
                        out.push(serde_json::json!({
                            "id": format!("giphy-{id}"),
                            "title": title,
                            "preview_url": preview,
                            "insert_url": full,
                            "source": "giphy",
                        }));
                    }
                }
            }
        }
        "tenor" => {
            if let Some(arr) = val.get("results").and_then(serde_json::Value::as_array) {
                for item in arr.iter().take(16) {
                    let id = item
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    let title = item
                        .get("content_description")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("GIF");
                    let preview = item
                        .pointer("/media_formats/tinygif/url")
                        .or_else(|| item.pointer("/media_formats/nanogif/url"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    let full = item
                        .pointer("/media_formats/gif/url")
                        .or_else(|| item.pointer("/media_formats/mediumgif/url"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or(preview);
                    if full.starts_with("https://") && preview.starts_with("https://") {
                        out.push(serde_json::json!({
                            "id": format!("tenor-{id}"),
                            "title": title,
                            "preview_url": preview,
                            "insert_url": full,
                            "source": "tenor",
                        }));
                    }
                }
            }
        }
        _ => {}
    }
    out
}
