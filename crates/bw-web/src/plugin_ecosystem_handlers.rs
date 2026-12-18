//! HTTP handlers, admin management UI, slot renderers, and background worker helpers for the
//! Optional Plugin Ecosystem (`PLG-001`, `PLG-002`, `PLG-006`).

use std::sync::atomic::Ordering;

use axum::body::Bytes;
use axum::extract::{Extension, Multipart, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use bw_core::media::{detect_mirrorable_image_mime, strip_image_metadata};
use bw_core::types::{BoardId, TopicId, UserId};
use bw_db::admin::AdminRepo;
use bw_db::forum::ForumRepo;
use bw_db::jobs::JobsRepo;
use bw_db::moderation::AuditRepo;
use bw_db::rbac::RbacRepo;
use bw_db::settings::SettingsRepo;
use bw_plugins::bluesky::{
    BlueskyRepo, SaveBlueskyConfigInput, build_bluesky_post_payload, publish_to_atproto,
    resolve_and_validate_pds_url,
};
use bw_plugins::rss_importer::{RssImporterRepo, resolve_and_validate_feed_url};
use bw_plugins::sponsors::{
    NewSponsorBannerInput, SponsorsRepo, normalize_slot_key, render_banner_html,
    validate_sponsor_target_url,
};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use sqlx::types::ipnetwork::IpNetwork;

use crate::auth_middleware::{AuthContext, AuthenticatedSession, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::error::WebError;
use crate::forum_handlers::{SiteChrome, ViewerContext, fmt_time, load_viewer_context};
use crate::security_headers::CspNonce;
use crate::state::AppState;
use crate::themes::{ThemeResolutionInput, ThemeViewMeta};

const MAX_SPONSOR_IMAGE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Deserialize)]
pub struct FlashQuery {
    pub msg: Option<String>,
    pub err: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CsrfForm {
    pub _csrf: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateRssFeedForm {
    pub _csrf: Option<String>,
    pub name: String,
    pub feed_url: String,
    pub board_id: i64,
    pub poll_interval_minutes: Option<i32>,
    pub max_items_per_poll: Option<i32>,
}

fn require_admin_session(auth: &AuthContext) -> Result<&AuthenticatedSession, WebError> {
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
    Ok(sess)
}

fn admin_plugin_theme(state: &AppState, ctx: &ViewerContext, auth: &AuthContext) -> ThemeViewMeta {
    let mut theme = state.themes.load().resolve_theme(&ThemeResolutionInput {
        is_admin_route: true,
        viewer_is_admin: true,
        site_default_theme: "default",
        site_default_scheme: &ctx.settings.theme_default_color_scheme,
        user_color_scheme: auth
            .session
            .as_ref()
            .and_then(|s| s.user.color_scheme.as_deref()),
        ..Default::default()
    });
    state.attach_dev_switcher(&mut theme, Some(auth));
    theme.live = crate::forum_handlers::build_live_chrome_meta(ctx, auth);
    theme
}

// ============================================================================
// PLG-001: RSS/Atom-to-Board Feed Importer
// ============================================================================

pub async fn admin_rss_importer_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<FlashQuery>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Administrator access required.".to_string(),
        ));
    }

    let ctx = load_viewer_context(&state, &auth).await?;
    let plugin_enabled = state.is_plugin_enabled("rss_importer").await;
    let feeds = RssImporterRepo::list_feeds(&state.pool).await?;
    let boards: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, name FROM boards ORDER BY sort_order ASC, id ASC")
            .fetch_all(&state.pool)
            .await
            .map_err(bw_db::error::DbError::from)?;

    let board_name_by_id = |bid: i64| -> String {
        boards
            .iter()
            .find(|(id, _)| *id == bid)
            .map_or_else(|| format!("Board #{bid}"), |(_, name)| name.clone())
    };

    let feeds_vm: Vec<serde_json::Value> = feeds
        .into_iter()
        .map(|f| {
            serde_json::json!({
                "id": f.id,
                "name": f.name,
                "feed_url": f.feed_url,
                "board_id": f.board_id,
                "board_name": board_name_by_id(f.board_id),
                "enabled": f.enabled,
                "poll_interval_minutes": f.poll_interval_minutes,
                "max_items_per_poll": f.max_items_per_poll,
                "last_polled_label": f.last_polled_at.map(|ts| fmt_time(ts).1).unwrap_or_else(|| "Never".to_string()),
                "last_status": f.last_status,
                "last_error": f.last_error,
                "items_imported_total": f.items_imported_total,
            })
        })
        .collect();

    let boards_vm: Vec<serde_json::Value> = boards
        .into_iter()
        .map(|(id, name)| serde_json::json!({ "id": id, "name": name }))
        .collect();

    let theme = admin_plugin_theme(&state, &ctx, &auth);
    let html = state.themes.load().render(
        "default",
        "pages/admin_plugin_rss.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "RSS/Atom Feed Importer".to_string() },
            "theme": theme,
            "page_title": "Plugin — RSS/Atom Feed Importer",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "plugin_enabled": plugin_enabled,
            "feeds": feeds_vm,
            "boards": boards_vm,
            "flash_msg": q.msg,
            "flash_err": q.err,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_rss_feed_create_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<CreateRssFeedForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_session(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let name = form.name.trim();
    if name.is_empty() || name.len() > 120 {
        return Err(WebError::BadRequest(
            "Feed name must be 1..120 characters.".to_string(),
        ));
    }
    let allow_loopback = state
        .allow_loopback_outbound_for_tests
        .load(Ordering::Relaxed);
    resolve_and_validate_feed_url(&form.feed_url, allow_loopback)
        .await
        .map_err(|e| WebError::BadRequest(e.to_string()))?;

    if ForumRepo::get_board(&state.pool, BoardId(form.board_id))
        .await?
        .is_none()
    {
        return Err(WebError::BadRequest("Target board not found.".to_string()));
    }

    let created = RssImporterRepo::create_feed(
        &state.pool,
        name,
        &form.feed_url,
        BoardId(form.board_id),
        Some(sess.user.user_id()),
        form.poll_interval_minutes.unwrap_or(60),
        form.max_items_per_poll.unwrap_or(10),
    )
    .await?;

    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.plugin.rss.create",
        "plg_rss_feeds",
        Some(created.id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "name": created.name, "board_id": created.board_id }),
    )
    .await?;

    Ok(Redirect::to(
        &state
            .urls
            .url_for("/admin/plugins/rss-importer?msg=Feed+added"),
    )
    .into_response())
}

pub async fn admin_rss_feed_toggle_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(feed_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_session(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    RssImporterRepo::toggle_feed(&state.pool, feed_id).await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/plugins/rss-importer")).into_response())
}

pub async fn admin_rss_feed_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(feed_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_session(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    RssImporterRepo::delete_feed(&state.pool, feed_id).await?;
    Ok(Redirect::to(
        &state
            .urls
            .url_for("/admin/plugins/rss-importer?msg=Feed+deleted"),
    )
    .into_response())
}

pub async fn admin_rss_feed_poll_now_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(feed_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_session(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    if !state.is_plugin_enabled("rss_importer").await {
        return Err(WebError::BadRequest(
            "Enable the RSS/Atom Feed Importer plugin before polling feeds.".to_string(),
        ));
    }
    let Some(feed) = RssImporterRepo::get_feed(&state.pool, feed_id).await? else {
        return Err(WebError::NotFound("Feed not found".to_string()));
    };
    let settings = SettingsRepo::load_all(&state.pool).await?;
    let allow_loopback = state
        .allow_loopback_outbound_for_tests
        .load(Ordering::Relaxed);
    match RssImporterRepo::poll_single_feed(
        &state.pool,
        &feed,
        &settings.search_ts_config,
        allow_loopback,
    )
    .await
    {
        Ok(outcome) => {
            let msg = format!(
                "Polled: {} imported, {} duplicates skipped",
                outcome.items_imported, outcome.items_skipped_dup
            );
            let encoded: String = url::form_urlencoded::byte_serialize(msg.as_bytes()).collect();
            Ok(Redirect::to(
                &state
                    .urls
                    .url_for(&format!("/admin/plugins/rss-importer?msg={encoded}")),
            )
            .into_response())
        }
        Err(err) => {
            let encoded: String =
                url::form_urlencoded::byte_serialize(err.to_string().as_bytes()).collect();
            Ok(Redirect::to(
                &state
                    .urls
                    .url_for(&format!("/admin/plugins/rss-importer?err={encoded}")),
            )
            .into_response())
        }
    }
}

/// Scheduled-task entrypoint (`rss_importer_poll`). No-ops cleanly when plugin is disabled.
pub async fn poll_due_rss_feeds(state: &AppState) -> Result<String, String> {
    if !state.is_plugin_enabled("rss_importer").await {
        return Ok("Skipped: rss_importer plugin is disabled.".to_string());
    }
    let settings = SettingsRepo::load_all(&state.pool)
        .await
        .map_err(|e| e.to_string())?;
    let due = RssImporterRepo::list_due_feeds(&state.pool)
        .await
        .map_err(|e| e.to_string())?;
    let allow_loopback = state
        .allow_loopback_outbound_for_tests
        .load(Ordering::Relaxed);
    let mut polled = 0usize;
    let mut imported = 0usize;
    let mut errors = 0usize;
    for feed in due {
        polled += 1;
        match RssImporterRepo::poll_single_feed(
            &state.pool,
            &feed,
            &settings.search_ts_config,
            allow_loopback,
        )
        .await
        {
            Ok(out) => imported += out.items_imported,
            Err(err) => {
                errors += 1;
                tracing::warn!(feed_id = feed.id, error = %err, "RSS feed poll failed");
            }
        }
    }
    Ok(format!(
        "Polled {polled} due RSS/Atom feed(s): imported {imported} topic(s), {errors} error(s)."
    ))
}

// ============================================================================
// PLG-002: Bluesky / ATProto Outbound Cross-Poster
// ============================================================================

pub async fn admin_bluesky_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<FlashQuery>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Administrator access required.".to_string(),
        ));
    }

    let ctx = load_viewer_context(&state, &auth).await?;
    let plugin_enabled = state.is_plugin_enabled("bluesky_crosspost").await;
    let cfg = BlueskyRepo::load_config(&state.pool).await?;
    let boards: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, name FROM boards ORDER BY sort_order ASC, id ASC")
            .fetch_all(&state.pool)
            .await
            .map_err(bw_db::error::DbError::from)?;
    let deliveries = BlueskyRepo::list_recent_deliveries(&state.pool, 25).await?;
    let eval = ctx.evaluator();

    let boards_vm: Vec<serde_json::Value> = boards
        .into_iter()
        .map(|(id, name)| {
            let is_public = eval.can_board(None, "board.view", BoardId(id));
            serde_json::json!({
                "id": id,
                "name": name,
                "is_public": is_public,
                "selected": cfg.enabled_board_ids.contains(&id),
            })
        })
        .collect();

    let deliveries_vm: Vec<serde_json::Value> = deliveries
        .into_iter()
        .map(|d| {
            serde_json::json!({
                "id": d.id,
                "topic_id": d.topic_id,
                "board_id": d.board_id,
                "status": d.status,
                "at_uri": d.at_uri,
                "error_message": d.error_message,
                "created_label": fmt_time(d.created_at).1,
            })
        })
        .collect();

    let theme = admin_plugin_theme(&state, &ctx, &auth);
    let html = state.themes.load().render(
        "default",
        "pages/admin_plugin_bluesky.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Bluesky Cross-Poster".to_string() },
            "theme": theme,
            "page_title": "Plugin — Bluesky / ATProto Cross-Poster",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "plugin_enabled": plugin_enabled,
            "private_forum_mode": !ctx.settings.allow_guest_access,
            "cfg": {
                "pds_url": cfg.pds_url,
                "handle": cfg.handle,
                "has_password": cfg.has_password(),
                "include_excerpt": cfg.include_excerpt,
                "max_excerpt_chars": cfg.max_excerpt_chars,
            },
            "boards": boards_vm,
            "deliveries": deliveries_vm,
            "flash_msg": q.msg,
            "flash_err": q.err,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_bluesky_config_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, WebError> {
    let sess = require_admin_session(&auth)?;
    let mut csrf: Option<String> = None;
    let mut pds_url = "https://bsky.social".to_string();
    let mut handle = String::new();
    let mut app_password: Option<String> = None;
    let mut clear_password = false;
    let mut include_excerpt = false;
    let mut max_excerpt_chars: i32 = 180;
    let mut board_ids: Vec<i64> = Vec::new();

    for (k, v) in url::form_urlencoded::parse(&body) {
        match k.as_ref() {
            "_csrf" => csrf = Some(v.into_owned()),
            "pds_url" => {
                if !v.trim().is_empty() {
                    pds_url = v.trim().to_string();
                }
            }
            "handle" => handle = v.trim().to_string(),
            "app_password" => {
                if !v.trim().is_empty() {
                    app_password = Some(v.into_owned());
                }
            }
            "clear_password" => clear_password = v == "1" || v == "on",
            "include_excerpt" => include_excerpt = v == "1" || v == "on",
            "max_excerpt_chars" => {
                if let Ok(n) = v.parse::<i32>() {
                    max_excerpt_chars = n;
                }
            }
            "board_ids" => {
                if let Ok(id) = v.parse::<i64>()
                    && !board_ids.contains(&id)
                {
                    board_ids.push(id);
                }
            }
            _ => {}
        }
    }

    verify_csrf(&state, &headers, sess, csrf.as_deref())?;

    let allow_loopback = state
        .allow_loopback_outbound_for_tests
        .load(Ordering::Relaxed);
    resolve_and_validate_pds_url(&pds_url, allow_loopback)
        .await
        .map_err(|e| WebError::BadRequest(e.to_string()))?;

    // Only keep guest-viewable boards in the allowlist so private boards are never registered.
    let snapshot = RbacRepo::load_permission_snapshot(&state.pool).await?;
    let eval = bw_core::rbac::PermissionEvaluator::new(&snapshot);
    board_ids.retain(|&bid| eval.can_board(None, "board.view", BoardId(bid)));

    BlueskyRepo::save_config(
        &state.pool,
        &state.webhook_keyring,
        SaveBlueskyConfigInput {
            pds_url: &pds_url,
            handle: &handle,
            new_app_password: app_password.as_deref(),
            clear_password,
            enabled_board_ids: &board_ids,
            include_excerpt,
            max_excerpt_chars,
        },
    )
    .await
    .map_err(|e| WebError::BadRequest(e.to_string()))?;

    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.plugin.bluesky.config",
        "plg_bluesky_config",
        Some(1),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({
            "handle": handle,
            "board_count": board_ids.len(),
            "password_updated": app_password.is_some(),
            "password_cleared": clear_password,
        }),
    )
    .await?;

    Ok(Redirect::to(
        &state
            .urls
            .url_for("/admin/plugins/bluesky?msg=Settings+saved"),
    )
    .into_response())
}

/// Enqueues a `"bluesky.crosspost"` background job only if:
/// 1. `bluesky_crosspost` plugin is enabled
/// 2. Private Forum Mode is OFF (`allow_guest_access == true`)
/// 3. The board is guest-viewable (public/unrestricted) AND selected in `enabled_board_ids`
/// 4. Bluesky handle + encrypted app password are configured.
pub async fn maybe_enqueue_bluesky_crosspost(
    state: &AppState,
    ctx: &ViewerContext,
    board_id: BoardId,
    topic_id: TopicId,
    title: &str,
    excerpt: &str,
    canonical_url: &str,
) {
    if !state.is_plugin_enabled("bluesky_crosspost").await {
        return;
    }
    // Hard privacy block: NEVER cross-post in Private Forum Mode.
    if !ctx.settings.allow_guest_access || !state.allow_guest_access.load(Ordering::Relaxed) {
        return;
    }
    // Hard RBAC block: NEVER cross-post from private/restricted boards.
    if !ctx.evaluator().can_board(None, "board.view", board_id) {
        return;
    }
    let Ok(cfg) = BlueskyRepo::load_config(&state.pool).await else {
        return;
    };
    if cfg.handle.trim().is_empty() || !cfg.has_password() || !cfg.is_board_enabled(board_id) {
        return;
    }

    let _ = BlueskyRepo::record_delivery(&state.pool, topic_id, board_id, "queued", "", "").await;
    let _ = JobsRepo::enqueue(
        &state.pool,
        "bluesky.crosspost",
        serde_json::json!({
            "topic_id": topic_id.0,
            "board_id": board_id.0,
            "title": title,
            "excerpt": excerpt.chars().take(400).collect::<String>(),
            "canonical_url": canonical_url,
        }),
        4,
        None,
        3,
    )
    .await;
}

/// Background worker executor for `"bluesky.crosspost"`.
/// Re-checks plugin enabled state, Private Forum Mode, and public board RBAC at delivery time!
pub async fn execute_bluesky_crosspost_job(
    state: &AppState,
    topic_id: TopicId,
    board_id: BoardId,
    title: &str,
    excerpt: &str,
    canonical_url: &str,
) -> Result<(), String> {
    if !state.is_plugin_enabled("bluesky_crosspost").await {
        let _ = BlueskyRepo::record_delivery(
            &state.pool,
            topic_id,
            board_id,
            "skipped",
            "",
            "plugin disabled",
        )
        .await;
        return Ok(());
    }
    let settings = SettingsRepo::load_all(&state.pool)
        .await
        .map_err(|e| e.to_string())?;
    if !settings.allow_guest_access || !state.allow_guest_access.load(Ordering::Relaxed) {
        let _ = BlueskyRepo::record_delivery(
            &state.pool,
            topic_id,
            board_id,
            "skipped",
            "",
            "blocked by Private Forum Mode",
        )
        .await;
        return Ok(());
    }
    let snapshot = RbacRepo::load_permission_snapshot(&state.pool)
        .await
        .map_err(|e| e.to_string())?;
    let eval = bw_core::rbac::PermissionEvaluator::new(&snapshot);
    if !eval.can_board(None, "board.view", board_id) {
        let _ = BlueskyRepo::record_delivery(
            &state.pool,
            topic_id,
            board_id,
            "skipped",
            "",
            "blocked: restricted board",
        )
        .await;
        return Ok(());
    }
    // Verify topic still exists, is approved, and is not soft-deleted.
    let topic = ForumRepo::get_topic(&state.pool, topic_id)
        .await
        .map_err(|e| e.to_string())?;
    let Some(t) = topic else {
        return Ok(());
    };
    if !t.is_approved || t.deleted_at.is_some() || t.board_id != board_id.0 {
        let _ = BlueskyRepo::record_delivery(
            &state.pool,
            topic_id,
            board_id,
            "skipped",
            "",
            "topic unapproved, deleted, or moved",
        )
        .await;
        return Ok(());
    }

    let cfg = BlueskyRepo::load_config(&state.pool)
        .await
        .map_err(|e| e.to_string())?;
    if cfg.handle.trim().is_empty() || !cfg.has_password() || !cfg.is_board_enabled(board_id) {
        let _ = BlueskyRepo::record_delivery(
            &state.pool,
            topic_id,
            board_id,
            "skipped",
            "",
            "not configured or board disabled",
        )
        .await;
        return Ok(());
    }

    let app_password = BlueskyRepo::decrypt_app_password(&state.webhook_keyring, &cfg)
        .map_err(|e| e.to_string())?;
    let payload = build_bluesky_post_payload(
        title,
        excerpt,
        canonical_url,
        cfg.include_excerpt,
        usize::try_from(cfg.max_excerpt_chars.max(40)).unwrap_or(180),
    );
    let allow_loopback = state
        .allow_loopback_outbound_for_tests
        .load(Ordering::Relaxed);
    match publish_to_atproto(
        &cfg.pds_url,
        &cfg.handle,
        &app_password,
        &payload,
        allow_loopback,
    )
    .await
    {
        Ok(at_uri) => {
            let _ =
                BlueskyRepo::record_delivery(&state.pool, topic_id, board_id, "sent", &at_uri, "")
                    .await;
            Ok(())
        }
        Err(err) => {
            let _ = BlueskyRepo::record_delivery(
                &state.pool,
                topic_id,
                board_id,
                "failed",
                "",
                &err.to_string(),
            )
            .await;
            Err(err.to_string())
        }
    }
}

// ============================================================================
// PLG-006: Privacy-First Self-Hosted Sponsor & Banner Slots
// ============================================================================

/// Loads visible sponsor banners for a given UI slot, applies group exemptions, increments
/// local-only impression counters (no user/IP logging), and returns pure zero-CDN HTML.
pub async fn render_visible_sponsor_slot_html(
    state: &AppState,
    auth: &AuthContext,
    slot_key: &str,
) -> String {
    if !state.is_plugin_enabled("sponsors").await {
        return String::new();
    }
    let viewer_groups: Vec<i64> = auth
        .session
        .as_ref()
        .map(|s| s.identity.effective_group_ids.iter().map(|g| g.0).collect())
        .unwrap_or_default();
    let Ok(banners) =
        SponsorsRepo::list_visible_for_slot(&state.pool, slot_key, &viewer_groups).await
    else {
        return String::new();
    };
    if banners.is_empty() {
        return String::new();
    }
    let ids: Vec<i64> = banners.iter().map(|b| b.id).collect();
    let _ = SponsorsRepo::record_impressions(&state.pool, &ids).await;

    let mut out = String::new();
    for b in &banners {
        out.push_str(&render_banner_html(b, &state.urls.base_path));
    }
    out
}

pub async fn sponsor_click_redirect_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(banner_id): Path<i64>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("sponsors").await {
        return Err(WebError::NotFound("Plugin disabled".to_string()));
    }
    // Private Forum Mode safety: never redirect unauthenticated guests.
    if auth.session.is_none() && !state.allow_guest_access.load(Ordering::Relaxed) {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    }
    let Some(banner) = SponsorsRepo::get_by_id(&state.pool, banner_id).await? else {
        return Err(WebError::NotFound("Sponsor banner not found".to_string()));
    };
    if !banner.enabled {
        return Err(WebError::NotFound("Sponsor banner not found".to_string()));
    }
    let Some(safe_target) = validate_sponsor_target_url(&banner.target_url) else {
        return Err(WebError::BadRequest(
            "Invalid sponsor target URL".to_string(),
        ));
    };
    let _ = SponsorsRepo::record_click(&state.pool, banner.id).await;
    let dest = if safe_target.starts_with('/') {
        state.urls.url_for(&safe_target)
    } else {
        safe_target
    };
    Ok(Redirect::to(&dest).into_response())
}

pub async fn sponsor_media_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(banner_id): Path<i64>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("sponsors").await {
        return Err(WebError::NotFound("Plugin disabled".to_string()));
    }
    if auth.session.is_none() && !state.allow_guest_access.load(Ordering::Relaxed) {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    }
    let Some(banner) = SponsorsRepo::get_by_id(&state.pool, banner_id).await? else {
        return Err(WebError::NotFound("Banner not found".to_string()));
    };
    let (Some(blob_key), Some(mime)) = (banner.image_blob_key, banner.image_mime) else {
        return Err(WebError::NotFound("Banner image not found".to_string()));
    };
    let Some(data) = state
        .blob_store
        .get(&blob_key)
        .await
        .map_err(|_| WebError::NotFound("Banner image missing from storage".to_string()))?
    else {
        return Err(WebError::NotFound(
            "Banner image missing from storage".to_string(),
        ));
    };

    let mut headers = HeaderMap::new();
    if let Ok(ct) = HeaderValue::from_str(&mime) {
        headers.insert(header::CONTENT_TYPE, ct);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=300"),
    );
    Ok((StatusCode::OK, headers, data).into_response())
}

pub async fn admin_sponsors_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<FlashQuery>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Administrator access required.".to_string(),
        ));
    }

    let ctx = load_viewer_context(&state, &auth).await?;
    let plugin_enabled = state.is_plugin_enabled("sponsors").await;
    let banners = SponsorsRepo::list_all(&state.pool).await?;
    let groups = AdminRepo::list_groups(&state.pool).await?;

    let group_name = |gid: i64| -> String {
        groups
            .iter()
            .find(|g| g.id == gid)
            .map_or_else(|| format!("Group #{gid}"), |g| g.name.clone())
    };

    let banners_vm: Vec<serde_json::Value> = banners
        .into_iter()
        .map(|b| {
            let exempt_labels: Vec<String> =
                b.exempt_group_ids.iter().map(|&id| group_name(id)).collect();
            serde_json::json!({
                "id": b.id,
                "title": b.title,
                "slot_key": b.slot_key,
                "body_text": b.body_text,
                "cta_label": b.cta_label,
                "target_url": b.target_url,
                "has_image": b.image_blob_key.is_some(),
                "image_url": b.image_blob_key.as_ref().map(|_| state.urls.url_for(&format!("/plugins/sponsors/media/{}", b.id))),
                "exempt_labels": exempt_labels.join(", "),
                "enabled": b.enabled,
                "track_counters": b.track_counters,
                "impression_count": b.impression_count,
                "click_count": b.click_count,
                "sort_order": b.sort_order,
            })
        })
        .collect();

    let groups_vm: Vec<serde_json::Value> = groups
        .into_iter()
        .map(|g| serde_json::json!({ "id": g.id, "name": g.name }))
        .collect();

    let theme = admin_plugin_theme(&state, &ctx, &auth);
    let html = state.themes.load().render(
        "default",
        "pages/admin_plugin_sponsors.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Sponsor & Banner Slots".to_string() },
            "theme": theme,
            "page_title": "Plugin — Sponsor & Banner Slots",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "plugin_enabled": plugin_enabled,
            "banners": banners_vm,
            "groups": groups_vm,
            "flash_msg": q.msg,
            "flash_err": q.err,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_sponsor_create_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, WebError> {
    let sess = require_admin_session(&auth)?;

    let mut csrf: Option<String> = None;
    let mut title = String::new();
    let mut slot_key_raw = "header".to_string();
    let mut body_text = String::new();
    let mut cta_label = String::new();
    let mut target_url = String::new();
    let mut alt_text = String::new();
    let mut exempt_group_ids: Vec<i64> = Vec::new();
    let mut track_counters = false;
    let mut sort_order: i32 = 0;
    let mut image_bytes: Option<Vec<u8>> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| WebError::BadRequest(format!("Invalid multipart form: {e}")))?
    {
        let name = field.name().unwrap_or("").to_string();
        if name == "image" {
            let data = field
                .bytes()
                .await
                .map_err(|e| WebError::BadRequest(format!("Failed reading image upload: {e}")))?;
            if !data.is_empty() {
                if data.len() > MAX_SPONSOR_IMAGE_BYTES {
                    return Err(WebError::BadRequest(
                        "Sponsor image exceeds 4 MB limit.".to_string(),
                    ));
                }
                image_bytes = Some(data.to_vec());
            }
        } else {
            let val = field.text().await.unwrap_or_default();
            match name.as_str() {
                "_csrf" => csrf = Some(val),
                "title" => title = val,
                "slot_key" => slot_key_raw = val,
                "body_text" => body_text = val,
                "cta_label" => cta_label = val,
                "target_url" => target_url = val,
                "alt_text" => alt_text = val,
                "track_counters" => track_counters = val == "1" || val == "on",
                "sort_order" => sort_order = val.trim().parse::<i32>().unwrap_or(0),
                "exempt_group_ids" => {
                    if let Ok(gid) = val.trim().parse::<i64>()
                        && !exempt_group_ids.contains(&gid)
                    {
                        exempt_group_ids.push(gid);
                    }
                }
                _ => {}
            }
        }
    }

    verify_csrf(&state, &headers, sess, csrf.as_deref())?;

    if title.trim().is_empty() || title.trim().len() > 140 {
        return Err(WebError::BadRequest(
            "Banner title must be 1..140 characters.".to_string(),
        ));
    }
    let Some(slot_key) = normalize_slot_key(&slot_key_raw) else {
        return Err(WebError::BadRequest(
            "Invalid slot (choose header, footer, or between_posts).".to_string(),
        ));
    };
    let Some(valid_target) = validate_sponsor_target_url(&target_url) else {
        return Err(WebError::BadRequest(
            "Target URL must be an https://, http://, or relative /... link.".to_string(),
        ));
    };

    let mut stored_blob_key: Option<String> = None;
    let mut stored_mime: Option<String> = None;
    if let Some(raw_img) = image_bytes {
        let Some((mime, ext)) = detect_mirrorable_image_mime(&raw_img) else {
            return Err(WebError::BadRequest(
                "Sponsor image must be a valid JPEG, PNG, WebP, or GIF image.".to_string(),
            ));
        };
        let stripped = strip_image_metadata(mime, &raw_img);
        let hash_hex = hex::encode(Sha256::digest(&stripped));
        let key = format!("plg_sponsors/{}/{hash_hex}.{ext}", &hash_hex[0..2]);
        state
            .blob_store
            .put(&key, Bytes::from(stripped))
            .await
            .map_err(|e| WebError::Internal(format!("Failed saving sponsor image: {e}")))?;
        stored_blob_key = Some(key);
        stored_mime = Some(mime.to_string());
    }

    let created = SponsorsRepo::create_banner(
        &state.pool,
        NewSponsorBannerInput {
            title: &title,
            slot_key,
            body_text: &body_text,
            cta_label: &cta_label,
            target_url: &valid_target,
            image_blob_key: stored_blob_key.as_deref(),
            image_mime: stored_mime.as_deref(),
            alt_text: &alt_text,
            exempt_group_ids: &exempt_group_ids,
            track_counters,
            sort_order,
        },
    )
    .await?;

    AuditRepo::record(
        &state.pool,
        Some(UserId(sess.user.id)),
        &sess.user.display_name,
        "admin.plugin.sponsors.create",
        "plg_sponsors_banners",
        Some(created.id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "title": created.title, "slot_key": created.slot_key }),
    )
    .await?;

    Ok(Redirect::to(
        &state
            .urls
            .url_for("/admin/plugins/sponsors?msg=Banner+created"),
    )
    .into_response())
}

pub async fn admin_sponsor_toggle_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(banner_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_session(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    SponsorsRepo::toggle_banner(&state.pool, banner_id).await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/plugins/sponsors")).into_response())
}

pub async fn admin_sponsor_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(banner_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_session(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    if let Some(blob_key) = SponsorsRepo::delete_banner(&state.pool, banner_id).await? {
        let _ = state.blob_store.delete(&blob_key).await;
    }
    Ok(Redirect::to(
        &state
            .urls
            .url_for("/admin/plugins/sponsors?msg=Banner+deleted"),
    )
    .into_response())
}

pub async fn admin_sponsor_reset_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(banner_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_session(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    SponsorsRepo::reset_counters(&state.pool, banner_id).await?;
    Ok(Redirect::to(
        &state
            .urls
            .url_for("/admin/plugins/sponsors?msg=Counters+reset"),
    )
    .into_response())
}
