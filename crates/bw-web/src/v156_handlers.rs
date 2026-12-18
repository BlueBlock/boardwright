//! v1.5.6 HTTP handlers & background services:
//! - Opt-In External Image Mirroring & Local Cache Serving (`/media/external/{url_hash}`, `BP-021`)
//! - Bulk Topic Moderation (`POST /mod/boards/{board_id}/bulk-topics`, `BP-020`)
//! - Inline Post Quick-Edit Data API (`GET /posts/{post_id}/edit-data`, `BP-020`)

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use bw_core::media::{
    detect_mirrorable_image_mime, external_image_blob_key, external_image_url_hash,
    extract_external_img_urls, is_external_image_domain_blocked, rewrite_html_external_images,
    strip_image_metadata,
};
use bw_core::ssrf::is_publicly_routable_ip;
use bw_core::types::{BoardId, PostId, TopicId, UserId};
use bw_db::forum::ForumRepo;
use bw_db::jobs::JobsRepo;
use bw_db::media::MediaRepo;
use bw_db::moderation::{AuditRepo, ModRepo};
use bw_db::settings::{MirrorExternalImagesMode, SettingsRepo};
use bw_db::v156::ExternalImageCacheRepo;
use chrono::Utc;
use serde::Deserialize;
use sqlx::types::ipnetwork::IpNetwork;

use crate::auth_middleware::{AuthContext, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::composer_handlers::is_safe_raster_mime;
use crate::error::WebError;
use crate::forum_handlers::{human_size, load_viewer_context, resource_path};
use crate::state::AppState;
use crate::url::slugify;

#[derive(Debug, Clone, Default)]
pub struct MirrorBackfillSummary {
    pub posts_scanned: usize,
    pub urls_seen: usize,
    pub mirrored_ok: usize,
    pub skipped_or_failed: usize,
}

#[derive(Debug, Deserialize)]
pub struct PurgeExternalImageForm {
    _csrf: Option<String>,
    target: String,
}

/// Serves a mirrored external image from `BlobStore`.
/// NOTE: Never exempted in `auth_middleware.rs`, so Private Forum Mode (`allow_guest_access = false`)
/// automatically enforces authentication and emits `Cache-Control: private, no-store` + `Vary: Cookie`.
pub async fn external_image_get(
    State(state): State<AppState>,
    Path(url_hash): Path<String>,
) -> Result<Response, WebError> {
    let clean_hash = url_hash.trim().to_ascii_lowercase();
    if clean_hash.len() != 64 || !clean_hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(WebError::NotFound("External image not found".to_string()));
    }

    let Some(rec) = ExternalImageCacheRepo::get_by_hash(&state.pool, &clean_hash).await? else {
        return Err(WebError::NotFound("External image not found".to_string()));
    };
    if rec.status != "ok" {
        return Err(WebError::NotFound("External image unavailable".to_string()));
    }
    let Some(blob_key) = rec.blob_key else {
        return Err(WebError::NotFound("External image unavailable".to_string()));
    };
    let content_type = rec
        .content_type
        .as_deref()
        .filter(|m| is_safe_raster_mime(m))
        .ok_or_else(|| WebError::NotFound("Unsupported cached media type".to_string()))?;

    let _ = ExternalImageCacheRepo::touch_accessed(&state.pool, &clean_hash).await;

    if let Ok(Some(presigned)) = state
        .blob_store
        .presign_get(&blob_key, Duration::from_secs(300), None)
        .await
    {
        return Ok((
            StatusCode::FOUND,
            [
                (header::LOCATION, presigned),
                (header::CACHE_CONTROL, "private, no-store".to_string()),
            ],
        )
            .into_response());
    }

    let Some(bytes) = state
        .blob_store
        .get(&blob_key)
        .await
        .map_err(|_| WebError::NotFound("External image blob missing".to_string()))?
    else {
        return Err(WebError::NotFound(
            "External image blob missing".to_string(),
        ));
    };

    let mut headers = HeaderMap::new();
    if let Ok(hv) = HeaderValue::from_str(content_type) {
        headers.insert(header::CONTENT_TYPE, hv);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    if !state.allow_guest_access.load(Ordering::Relaxed) {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        headers.insert(header::VARY, HeaderValue::from_static("Cookie"));
    } else {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    }

    Ok((StatusCode::OK, headers, bytes).into_response())
}

/// Serves locally cached Embeds v3 thumbnails from `BlobStore` (`BP-053`).
/// Never allowlisted for Private Forum Mode guests.
pub async fn embed_thumbnail_get(
    State(state): State<AppState>,
    Path(url_hash_hex): Path<String>,
) -> Result<Response, WebError> {
    let clean_hex = url_hash_hex.trim().to_ascii_lowercase();
    if clean_hex.len() != 64 || !clean_hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(WebError::NotFound("Embed thumbnail not found".to_string()));
    }
    let raw_hash =
        hex::decode(&clean_hex).map_err(|_| WebError::NotFound("Invalid hash".to_string()))?;

    let row: Option<(Option<String>, String)> = sqlx::query_as(
        "SELECT thumbnail_key, thumbnail_content_type
         FROM plg_embeds_cache
         WHERE url_hash = $1 AND status = 'ok' AND thumbnail_key IS NOT NULL",
    )
    .bind(&raw_hash)
    .fetch_optional(&state.pool)
    .await
    .map_err(bw_db::error::DbError::from)?;

    let Some((Some(blob_key), raw_ct)) = row else {
        return Err(WebError::NotFound("Embed thumbnail not found".to_string()));
    };
    let content_type = if is_safe_raster_mime(&raw_ct) {
        raw_ct
    } else {
        "image/jpeg".to_string()
    };

    let _ = sqlx::query("UPDATE plg_embeds_cache SET last_accessed_at = NOW() WHERE url_hash = $1")
        .bind(&raw_hash)
        .execute(&state.pool)
        .await;

    if let Ok(Some(presigned)) = state
        .blob_store
        .presign_get(&blob_key, Duration::from_secs(300), None)
        .await
    {
        return Ok((
            StatusCode::FOUND,
            [
                (header::LOCATION, presigned),
                (header::CACHE_CONTROL, "private, no-store".to_string()),
            ],
        )
            .into_response());
    }

    let Some(bytes) = state
        .blob_store
        .get(&blob_key)
        .await
        .map_err(|_| WebError::NotFound("Embed thumbnail blob missing".to_string()))?
    else {
        return Err(WebError::NotFound(
            "Embed thumbnail blob missing".to_string(),
        ));
    };

    let mut headers = HeaderMap::new();
    if let Ok(hv) = HeaderValue::from_str(&content_type) {
        headers.insert(header::CONTENT_TYPE, hv);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    if !state.allow_guest_access.load(Ordering::Relaxed) {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        headers.insert(header::VARY, HeaderValue::from_static("Cookie"));
    } else {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=86400"),
        );
    }

    Ok((StatusCode::OK, headers, bytes).into_response())
}

/// Enqueues async background mirror jobs for external `<img src="https://...">` URLs in a post's HTML
/// whenever `media.mirror_external_images` is enabled (`mirror_new` or `mirror_all`).
pub async fn enqueue_external_images_for_html(state: &AppState, html: &str) {
    let settings = match SettingsRepo::load_all(&state.pool).await {
        Ok(s) => s,
        Err(_) => return,
    };
    if settings.mirror_external_images == MirrorExternalImagesMode::Off {
        return;
    }
    let urls = extract_external_img_urls(html);
    for url in urls {
        if is_external_image_domain_blocked(&url, &settings.mirror_blocked_domains) {
            continue;
        }
        let hash = external_image_url_hash(&url);
        if let Ok(Some(existing)) = ExternalImageCacheRepo::get_by_hash(&state.pool, &hash).await
            && (existing.status == "ok"
                || existing.status == "purged"
                || existing.next_retry_at.is_some_and(|nr| nr > Utc::now()))
        {
            continue;
        }
        let _ = JobsRepo::enqueue(
            &state.pool,
            "media.mirror_external_image",
            serde_json::json!({ "url": url }),
            10,
            None,
            3,
        )
        .await;
    }
}

/// Resolves cached external image hashes in one batched query and non-destructively rewrites
/// `<img src="...">` URLs inside `html_bodies` to local `/media/external/{hash}` paths.
pub async fn apply_mirrored_images_to_bodies(
    state: &AppState,
    mode: MirrorExternalImagesMode,
    html_bodies: &mut [String],
) {
    if mode == MirrorExternalImagesMode::Off || html_bodies.is_empty() {
        return;
    }
    let mut url_to_hash: HashMap<String, String> = HashMap::new();
    for html in html_bodies.iter() {
        for url in extract_external_img_urls(html) {
            url_to_hash
                .entry(url.clone())
                .or_insert_with(|| external_image_url_hash(&url));
        }
    }
    if url_to_hash.is_empty() {
        return;
    }
    let hashes: Vec<String> = url_to_hash.values().cloned().collect();
    let Ok(cached) = ExternalImageCacheRepo::list_ok_by_hashes(&state.pool, &hashes).await else {
        return;
    };
    if cached.is_empty() {
        return;
    }
    let mut url_to_local: HashMap<String, String> = HashMap::with_capacity(cached.len());
    for (url, hash) in &url_to_hash {
        if cached.contains_key(hash) {
            url_to_local.insert(
                url.clone(),
                state.urls.url_for(&format!("/media/external/{hash}")),
            );
        }
    }
    if url_to_local.is_empty() {
        return;
    }
    for html in html_bodies.iter_mut() {
        *html = rewrite_html_external_images(html, &url_to_local);
    }
}

/// Fetches a single external image with strict SSRF IP-pinning, magic-byte validation,
/// EXIF stripping, per-image size cap, and total mirror storage budget enforcement.
pub async fn mirror_single_external_image(state: &AppState, raw_url: &str) -> Result<bool, String> {
    let url = raw_url.trim();
    let hash = external_image_url_hash(url);
    let settings = SettingsRepo::load_all(&state.pool)
        .await
        .map_err(|e| e.to_string())?;
    if settings.mirror_external_images == MirrorExternalImagesMode::Off {
        return Ok(false);
    }

    if let Ok(Some(existing)) = ExternalImageCacheRepo::get_by_hash(&state.pool, &hash).await {
        if existing.status == "ok" || existing.status == "purged" {
            return Ok(false);
        }
        if existing.next_retry_at.is_some_and(|nr| nr > Utc::now()) {
            return Ok(false);
        }
    }

    if is_external_image_domain_blocked(url, &settings.mirror_blocked_domains) {
        let _ =
            ExternalImageCacheRepo::record_failure(&state.pool, &hash, url, "Blocked by denylist")
                .await;
        return Ok(false);
    }

    let budget_bytes = settings
        .mirror_storage_budget_mb
        .saturating_mul(1024 * 1024);
    let used_bytes = ExternalImageCacheRepo::total_cached_bytes(&state.pool)
        .await
        .unwrap_or(0);
    if used_bytes >= budget_bytes {
        let _ = ExternalImageCacheRepo::record_failure(
            &state.pool,
            &hash,
            url,
            "External image mirror storage budget exceeded",
        )
        .await;
        return Ok(false);
    }

    let max_bytes =
        usize::try_from(settings.mirror_max_bytes.max(65_536)).unwrap_or(8 * 1024 * 1024);
    let raw_bytes = match fetch_ssrf_safe_bytes(url, max_bytes).await {
        Ok(b) => b,
        Err(reason) => {
            let _ = ExternalImageCacheRepo::record_failure(&state.pool, &hash, url, &reason).await;
            return Ok(false);
        }
    };

    let Some((mime, ext)) = detect_mirrorable_image_mime(&raw_bytes) else {
        let _ = ExternalImageCacheRepo::record_failure(
            &state.pool,
            &hash,
            url,
            "Rejected non-raster or unsupported image magic bytes",
        )
        .await;
        return Ok(false);
    };

    // Losslessly strips JPEG/PNG/WebP metadata while leaving animated GIF frames untouched.
    let cleaned = Bytes::from(strip_image_metadata(mime, &raw_bytes));
    let byte_size = i64::try_from(cleaned.len()).unwrap_or(0);
    if used_bytes.saturating_add(byte_size) > budget_bytes {
        let _ = ExternalImageCacheRepo::record_failure(
            &state.pool,
            &hash,
            url,
            "External image mirror storage budget exceeded",
        )
        .await;
        return Ok(false);
    }

    let blob_key = external_image_blob_key(&hash, ext);
    if let Err(err) = state.blob_store.put(&blob_key, cleaned).await {
        let _ = ExternalImageCacheRepo::record_failure(
            &state.pool,
            &hash,
            url,
            &format!("BlobStore write failed: {err}"),
        )
        .await;
        return Err(err.to_string());
    }

    ExternalImageCacheRepo::record_ok(&state.pool, &hash, url, &blob_key, mime, byte_size)
        .await
        .map_err(|e| e.to_string())?;
    Ok(true)
}

/// Scans historical posts containing external `<img src="http(s)://...">` tags and mirrors them.
pub async fn backfill_external_images(
    state: &AppState,
    limit: i64,
) -> Result<MirrorBackfillSummary, String> {
    let posts = ExternalImageCacheRepo::list_post_htmls_with_external_images(&state.pool, limit)
        .await
        .map_err(|e| e.to_string())?;
    let mut summary = MirrorBackfillSummary {
        posts_scanned: posts.len(),
        ..Default::default()
    };
    let mut seen = std::collections::HashSet::new();
    for (_post_id, html) in posts {
        for url in extract_external_img_urls(&html) {
            if !seen.insert(url.clone()) {
                continue;
            }
            summary.urls_seen += 1;
            match mirror_single_external_image(state, &url).await {
                Ok(true) => summary.mirrored_ok += 1,
                _ => summary.skipped_or_failed += 1,
            }
        }
    }
    Ok(summary)
}

/// Strictly SSRF-pinned HTTP GET following at most 3 redirects, re-validating resolved IPs on every hop.
async fn fetch_ssrf_safe_bytes(start_url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut current_url = start_url.to_string();
    for _hop in 0..=3 {
        let parsed = url::Url::parse(&current_url).map_err(|_| "Invalid URL".to_string())?;
        let scheme = parsed.scheme();
        if scheme != "https" && scheme != "http" {
            return Err("Only http/https schemes are permitted".to_string());
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| "URL missing host".to_string())?
            .to_string();
        let port = parsed
            .port_or_known_default()
            .ok_or_else(|| "URL missing port".to_string())?;

        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|_| "DNS lookup failed".to_string())?
            .collect();
        if addrs.is_empty() {
            return Err("DNS returned no addresses".to_string());
        }
        let mut pinned_addr: Option<SocketAddr> = None;
        for addr in &addrs {
            if !is_publicly_routable_ip(addr.ip()) {
                return Err("SSRF blocked: non-public IP address".to_string());
            }
            if pinned_addr.is_none() {
                pinned_addr = Some(*addr);
            }
        }
        let Some(pinned) = pinned_addr else {
            return Err("SSRF blocked: no public IP".to_string());
        };

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(6))
            .user_agent("Boardwright-ImageMirror/1.5")
            .resolve(&host, pinned)
            .build()
            .map_err(|e| format!("HTTP client error: {e}"))?;

        let resp = client
            .get(parsed.clone())
            .send()
            .await
            .map_err(|e| format!("Fetch failed: {e}"))?;

        if resp.status().is_redirection() {
            let loc = resp
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "Redirect missing Location header".to_string())?;
            let next = parsed
                .join(loc)
                .map_err(|_| "Invalid redirect target".to_string())?;
            current_url = next.to_string();
            continue;
        }
        if !resp.status().is_success() {
            return Err(format!("Origin returned HTTP {}", resp.status().as_u16()));
        }
        if let Some(len) = resp.content_length()
            && len > u64::try_from(max_bytes).unwrap_or(u64::MAX)
        {
            return Err(format!("Image exceeds max size cap ({max_bytes} bytes)"));
        }

        let mut resp = resp;
        let mut buf = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("Body read failed: {e}"))?
        {
            if buf.len().saturating_add(chunk.len()) > max_bytes {
                return Err(format!("Image exceeds max size cap ({max_bytes} bytes)"));
            }
            buf.extend_from_slice(&chunk);
        }
        if buf.is_empty() {
            return Err("Empty response body".to_string());
        }
        return Ok(buf);
    }
    Err("Too many redirects".to_string())
}

pub async fn admin_purge_external_image_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<PurgeExternalImageForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden("Admin access required.".to_string()));
    }
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let raw_target = form.target.trim();
    if raw_target.is_empty() {
        return Err(WebError::BadRequest(
            "Provide an image URL or 64-character SHA-256 hash.".to_string(),
        ));
    }
    let hash = if raw_target.len() == 64 && raw_target.chars().all(|c| c.is_ascii_hexdigit()) {
        raw_target.to_ascii_lowercase()
    } else {
        external_image_url_hash(raw_target)
    };

    if let Some(blob_key) = ExternalImageCacheRepo::purge_by_hash(&state.pool, &hash).await? {
        let _ = state.blob_store.delete(&blob_key).await;
    }
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "media.purge_external_image",
        "external_image",
        None,
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "url_hash": hash }),
    )
    .await;

    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .append_pair(
            "notice",
            &format!("Purged external image cache entry {hash}"),
        )
        .finish();
    Ok(Redirect::to(&format!(
        "{}?{encoded}",
        state.urls.url_for("/admin/maintenance")
    ))
    .into_response())
}

/// Bulk Topic Moderation on a board (`POST /mod/boards/{board_id}/bulk-topics`).
/// Re-verifies per-action board RBAC AND confirms every submitted `topic_id` belongs to `board_id`
/// (preventing cross-board topic ID tampering), writing an audit log entry for every modified topic.
pub async fn mod_board_bulk_topics_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(board_id): Path<i64>,
    body: Bytes,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };

    let mut csrf: Option<String> = None;
    let mut action = String::new();
    let mut dest_board_id: Option<i64> = None;
    let mut reason = String::new();
    let mut topic_ids: Vec<i64> = Vec::new();
    for (k, v) in url::form_urlencoded::parse(&body) {
        match k.as_ref() {
            "_csrf" => csrf = Some(v.into_owned()),
            "bulk_action" => action = v.trim().to_ascii_lowercase(),
            "dest_board_id" => dest_board_id = v.trim().parse::<i64>().ok(),
            "reason" => reason = v.trim().to_string(),
            "topic_ids" => {
                if let Ok(tid) = v.trim().parse::<i64>()
                    && tid > 0
                    && !topic_ids.contains(&tid)
                {
                    topic_ids.push(tid);
                }
            }
            _ => {}
        }
    }
    verify_csrf(&state, &headers, sess, csrf.as_deref())?;

    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let bid = BoardId(board_id);
    let Some(board) = ForumRepo::get_board(&state.pool, bid).await? else {
        return Err(WebError::NotFound("Board not found".to_string()));
    };
    if !eval.can_board(Some(&sess.identity), "board.view", bid) {
        return Err(WebError::NotFound("Board not found".to_string()));
    }

    if topic_ids.is_empty() {
        return Ok(Redirect::to(&state.urls.url_for(&resource_path(
            "boards",
            board.id,
            &board.slug,
        )))
        .into_response());
    }
    if topic_ids.len() > 100 {
        return Err(WebError::BadRequest(
            "Too many topics selected (max 100 per bulk action).".to_string(),
        ));
    }

    let required_perm = match action.as_str() {
        "lock" | "unlock" => "mod.lock_any",
        "sticky" | "unsticky" => "mod.sticky",
        "move" => "mod.move",
        "delete" => "mod.delete_any",
        _ => {
            return Err(WebError::BadRequest(
                "Unsupported bulk moderation action.".to_string(),
            ));
        }
    };
    if !eval.can_board(Some(&sess.identity), required_perm, bid) {
        return Err(WebError::Forbidden(
            "You do not have permission for this bulk moderation action.".to_string(),
        ));
    }
    if action == "move" {
        let dest = dest_board_id
            .ok_or_else(|| WebError::BadRequest("Destination board required.".to_string()))?;
        if !eval.can_board(Some(&sess.identity), "board.view", BoardId(dest)) {
            return Err(WebError::Forbidden(
                "No access to destination board.".to_string(),
            ));
        }
    }

    let ip = Some(IpNetwork::from(client_ip));
    for raw_tid in topic_ids {
        let tid = TopicId(raw_tid);
        let Some(topic) = ForumRepo::get_topic(&state.pool, tid).await? else {
            continue;
        };
        // Strict board ownership check: ignore tampered topic IDs belonging to other boards.
        if topic.board_id != board.id {
            return Err(WebError::Forbidden(
                "Cross-board topic ID tampering rejected.".to_string(),
            ));
        }
        match action.as_str() {
            "lock" | "unlock" => {
                ModRepo::set_topic_locked(&state.pool, tid, action == "lock").await?;
                AuditRepo::record(
                    &state.pool,
                    Some(sess.user.user_id()),
                    &sess.user.display_name,
                    &format!("topic.bulk_{action}"),
                    "topic",
                    Some(raw_tid),
                    ip,
                    serde_json::json!({ "board_id": board.id }),
                )
                .await?;
            }
            "sticky" | "unsticky" => {
                ModRepo::set_topic_sticky(&state.pool, tid, action == "sticky").await?;
                AuditRepo::record(
                    &state.pool,
                    Some(sess.user.user_id()),
                    &sess.user.display_name,
                    &format!("topic.bulk_{action}"),
                    "topic",
                    Some(raw_tid),
                    ip,
                    serde_json::json!({ "board_id": board.id }),
                )
                .await?;
            }
            "move" => {
                let dest = dest_board_id.unwrap_or(board.id);
                if dest != board.id {
                    ModRepo::move_topic(&state.pool, tid, BoardId(dest)).await?;
                    AuditRepo::record(
                        &state.pool,
                        Some(sess.user.user_id()),
                        &sess.user.display_name,
                        "topic.bulk_move",
                        "topic",
                        Some(raw_tid),
                        ip,
                        serde_json::json!({ "from_board_id": board.id, "to_board_id": dest }),
                    )
                    .await?;
                }
            }
            "delete" => {
                let moved_bin = ModRepo::soft_delete_topic(
                    &state.pool,
                    tid,
                    sess.user.user_id(),
                    &reason,
                    ctx.settings.deletion_mode.clone(),
                )
                .await?;
                AuditRepo::record(
                    &state.pool,
                    Some(sess.user.user_id()),
                    &sess.user.display_name,
                    "topic.bulk_delete",
                    "topic",
                    Some(raw_tid),
                    ip,
                    serde_json::json!({ "board_id": board.id, "reason": reason, "recycle_bin_id": moved_bin.map(|b| b.0) }),
                )
                .await?;
            }
            _ => {}
        }
    }

    Ok(Redirect::to(
        &state
            .urls
            .url_for(&resource_path("boards", board.id, &board.slug)),
    )
    .into_response())
}

/// JSON API returning editable raw source + existing attachments for Inline Post Quick-Edit (`BP-020`).
pub async fn post_edit_data_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(post_id): Path<i64>,
) -> Result<Json<serde_json::Value>, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let Some(post) = ForumRepo::get_post(&state.pool, PostId(post_id)).await? else {
        return Err(WebError::NotFound("Post not found".to_string()));
    };
    if post.deleted_at.is_some() {
        return Err(WebError::BadRequest(
            "Cannot edit a deleted post".to_string(),
        ));
    }
    let Some(topic) = ForumRepo::get_topic(&state.pool, TopicId(post.topic_id)).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    if !eval.can_edit_post(
        Some(&sess.identity),
        BoardId(post.board_id),
        post.author_id.map(UserId),
        topic.is_locked,
        post.created_at,
        None,
        Utc::now(),
    ) {
        return Err(WebError::Forbidden("Cannot edit this post".to_string()));
    }

    let can_upload = eval.can_board(
        Some(&sess.identity),
        "attachment.upload",
        BoardId(post.board_id),
    );
    let existing_atts: Vec<serde_json::Value> = MediaRepo::list_attachments_for_posts(
        &state.pool,
        &[PostId(post.id)],
    )
    .await
    .ok()
    .and_then(|mut m| m.remove(&PostId(post.id)))
    .unwrap_or_default()
    .into_iter()
    .map(|a| {
        serde_json::json!({
            "id": a.id,
            "filename": a.filename,
            "size_label": human_size(a.size_bytes),
            "url": state.urls.url_for(&format!("/attachments/{}/{}", a.id, slugify(&a.filename))),
            "is_image": is_safe_raster_mime(&a.mime_type),
        })
    })
    .collect();

    Ok(Json(serde_json::json!({
        "id": post.id,
        "subject": post.subject,
        "body_raw": post.body_raw,
        "body_format": post.body_format,
        "edit_reason": post.edit_reason,
        "can_upload": can_upload,
        "attachments": existing_atts,
    })))
}
