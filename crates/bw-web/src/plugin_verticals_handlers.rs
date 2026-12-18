//! HTTP handlers for Optional First-Party Vertical Plugins:
//! - `PLG-003` Classifieds / Marketplace Boards (`classifieds`)
//! - `PLG-004` Downloads & Resource Directory (`downloads`)

use axum::body::Bytes;
use axum::extract::{Extension, Multipart, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use bw_core::media::{detect_mirrorable_image_mime, strip_image_metadata};
use bw_core::types::{BoardId, BodyFormat, TopicId};
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::moderation::AuditRepo;
use bw_plugins::classifieds::{
    CLASSIFIED_STATUSES, ClassifiedsRepo, format_price_label, normalize_currency, normalize_status,
    status_label,
};
use bw_plugins::downloads::{
    DownloadsRepo, NewDownloadResourceInput, NewDownloadVersionInput, can_view_linked_board,
    sanitize_download_filename,
};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use sqlx::types::ipnetwork::IpNetwork;

use crate::auth_middleware::{AuthContext, AuthenticatedSession, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::error::WebError;
use crate::forum_handlers::{
    SiteChrome, ViewerContext, fmt_time, human_size, load_viewer_context, resolve_page_theme,
    resource_path,
};
use crate::security_headers::CspNonce;
use crate::state::AppState;
use crate::themes::{ThemeResolutionInput, ThemeViewMeta};
use crate::url::slugify;

const MAX_DOWNLOAD_FILE_BYTES: usize = 50 * 1024 * 1024;
const MAX_SCREENSHOT_BYTES: usize = 6 * 1024 * 1024;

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
pub struct ClassifiedsDirQuery {
    pub status: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub board_id: Option<i64>,
    pub q: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ClassifiedStatusForm {
    pub _csrf: Option<String>,
    pub status: String,
    pub next: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AdminClassifiedBoardForm {
    pub _csrf: Option<String>,
    pub board_id: i64,
    pub enabled: Option<String>,
    pub default_currency: Option<String>,
    pub default_expiry_days: Option<i32>,
    pub auto_lock_on_sold: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DownloadsListQuery {
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub category: Option<i64>,
    pub q: Option<String>,
    pub sort: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AdminDownloadCategoryForm {
    pub _csrf: Option<String>,
    pub name: String,
    pub description: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub linked_board_id: Option<i64>,
    pub sort_order: Option<i32>,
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

fn admin_theme(state: &AppState, ctx: &ViewerContext, auth: &AuthContext) -> ThemeViewMeta {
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

fn can_upload_downloads(ctx: &ViewerContext, sess: &AuthenticatedSession) -> bool {
    if sess.identity.is_admin || sess.identity.is_staff {
        return true;
    }
    if ctx
        .evaluator()
        .can_global(Some(&sess.identity), "downloads.upload")
    {
        return true;
    }
    let has_explicit = sess.identity.effective_group_ids.iter().any(|gid| {
        ctx.snapshot
            .global_rules
            .contains_key(&(*gid, "downloads.upload".to_string()))
    });
    !has_explicit
}

// ============================================================================
// PLG-003: Classifieds / Marketplace Board Mode
// ============================================================================

pub async fn classifieds_directory_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<ClassifiedsDirQuery>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("classifieds").await {
        return Err(WebError::NotFound(
            "Classifieds plugin is disabled".to_string(),
        ));
    }
    let ctx = load_viewer_context(&state, &auth).await?;
    let active_status = q.status.as_deref().and_then(normalize_status);
    let listings = ClassifiedsRepo::list_directory(
        &state.pool,
        &ctx.allowed_boards,
        active_status,
        q.board_id,
        q.q.as_deref(),
        50,
        0,
    )
    .await?;

    let listings_vm: Vec<serde_json::Value> = listings
        .into_iter()
        .map(|l| {
            let is_closed = matches!(l.status.as_str(), "sold" | "expired");
            serde_json::json!({
                "topic_id": l.topic_id,
                "title": l.topic_title,
                "url": state.urls.url_for(&resource_path("topics", l.topic_id, &l.topic_slug)),
                "board_name": l.board_name,
                "board_url": state.urls.url_for(&resource_path("boards", l.board_id, &l.board_slug)),
                "author_name": l.author_name_snapshot,
                "is_locked": l.is_locked,
                "status": l.status,
                "status_label": status_label(&l.status),
                "is_closed": is_closed,
                "price_label": format_price_label(l.price_cents, &l.currency),
                "location": l.location,
                "condition": l.item_condition,
                "created_label": fmt_time(l.created_at).1,
                "expires_label": l.expires_at.map(|ts| fmt_time(ts).1),
            })
        })
        .collect();

    let statuses_vm: Vec<serde_json::Value> = CLASSIFIED_STATUSES
        .iter()
        .map(|(k, label)| {
            serde_json::json!({
                "key": k,
                "label": label,
                "active": active_status == Some(*k),
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/classifieds_directory.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Classifieds".to_string() },
            "theme": theme,
            "page_title": "Classifieds Directory",
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
            "viewer_is_staff": auth.session.as_ref().is_some_and(|s| s.identity.is_staff || s.identity.is_admin),
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "listings": listings_vm,
            "statuses": statuses_vm,
            "active_status": active_status.unwrap_or(""),
            "search_q": q.q.unwrap_or_default(),
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn classified_status_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(topic_id): Path<i64>,
    axum::Form(form): axum::Form<ClassifiedStatusForm>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("classifieds").await {
        return Err(WebError::NotFound(
            "Classifieds plugin is disabled".to_string(),
        ));
    }
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let ctx = load_viewer_context(&state, &auth).await?;
    let Some(topic) = ForumRepo::get_topic(&state.pool, TopicId(topic_id)).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    let bid = BoardId(topic.board_id);
    if !ctx
        .evaluator()
        .can_board(Some(&sess.identity), "board.view", bid)
    {
        return Err(WebError::NotFound("Topic not found".to_string()));
    }
    let is_owner = topic.author_id == Some(sess.user.id);
    let can_mod = sess.identity.is_admin
        || sess.identity.is_staff
        || ctx
            .evaluator()
            .can_board(Some(&sess.identity), "mod.lock", bid);
    if !is_owner && !can_mod {
        return Err(WebError::Forbidden(
            "Only the listing author or a moderator can change listing status.".to_string(),
        ));
    }

    let Some(next_status) = normalize_status(&form.status) else {
        return Err(WebError::BadRequest("Invalid listing status.".to_string()));
    };
    let board_cfg = ClassifiedsRepo::get_board_config(&state.pool, bid).await?;
    let auto_lock = board_cfg.as_ref().is_none_or(|c| c.auto_lock_on_sold);

    if ClassifiedsRepo::update_status(&state.pool, TopicId(topic.id), next_status, auto_lock)
        .await?
        .is_none()
    {
        return Err(WebError::NotFound(
            "Classified listing not found".to_string(),
        ));
    }

    let dest = form
        .next
        .as_deref()
        .filter(|u| state.urls.is_safe_next_url(u))
        .map_or_else(
            || {
                state
                    .urls
                    .url_for(&resource_path("topics", topic.id, &topic.slug))
            },
            ToOwned::to_owned,
        );
    Ok(Redirect::to(&dest).into_response())
}

pub async fn admin_classifieds_get(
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
    let plugin_enabled = state.is_plugin_enabled("classifieds").await;
    let boards: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, name FROM boards ORDER BY sort_order ASC, id ASC")
            .fetch_all(&state.pool)
            .await
            .map_err(bw_db::error::DbError::from)?;
    let configs = ClassifiedsRepo::list_board_configs(&state.pool).await?;

    let boards_vm: Vec<serde_json::Value> = boards
        .into_iter()
        .map(|(id, name)| {
            let cfg = configs.iter().find(|c| c.board_id == id);
            serde_json::json!({
                "id": id,
                "name": name,
                "enabled": cfg.is_some_and(|c| c.enabled),
                "default_currency": cfg.map_or("USD", |c| c.default_currency.as_str()),
                "default_expiry_days": cfg.map_or(30, |c| c.default_expiry_days),
                "auto_lock_on_sold": cfg.is_none_or(|c| c.auto_lock_on_sold),
            })
        })
        .collect();

    let theme = admin_theme(&state, &ctx, &auth);
    let html = state.themes.load().render(
        "default",
        "pages/admin_plugin_classifieds.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Classifieds Boards".to_string() },
            "theme": theme,
            "page_title": "Plugin — Classifieds / Marketplace Boards",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "plugin_enabled": plugin_enabled,
            "boards": boards_vm,
            "flash_msg": q.msg,
            "flash_err": q.err,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_classifieds_board_update_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<AdminClassifiedBoardForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_session(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    if ForumRepo::get_board(&state.pool, BoardId(form.board_id))
        .await?
        .is_none()
    {
        return Err(WebError::NotFound("Board not found".to_string()));
    }
    let enabled = form.enabled.is_some();
    let cur = normalize_currency(form.default_currency.as_deref().unwrap_or("USD"));
    let exp = form.default_expiry_days.unwrap_or(30);
    let auto_lock = form.auto_lock_on_sold.is_some();

    ClassifiedsRepo::upsert_board_config(
        &state.pool,
        BoardId(form.board_id),
        enabled,
        &cur,
        exp,
        auto_lock,
    )
    .await?;

    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.plugin.classifieds.board",
        "plg_classifieds_boards",
        Some(form.board_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "enabled": enabled, "currency": cur, "expiry_days": exp }),
    )
    .await?;

    Ok(Redirect::to(
        &state
            .urls
            .url_for("/admin/plugins/classifieds?msg=Board+updated"),
    )
    .into_response())
}

/// Scheduled-task entrypoint (`classifieds_expiry_sweep`). No-ops cleanly when plugin is disabled.
pub async fn sweep_classifieds_expiries(state: &AppState) -> Result<String, String> {
    if !state.is_plugin_enabled("classifieds").await {
        return Ok("Skipped: classifieds plugin is disabled.".to_string());
    }
    let (expired, reminded) = ClassifiedsRepo::sweep_expiries_and_reminders(&state.pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(format!(
        "Classifieds sweep complete: expired {expired} listing(s), sent {reminded} 48h reminder(s)."
    ))
}

// ============================================================================
// PLG-004: Downloads & Resource Directory
// ============================================================================

pub async fn downloads_index_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<DownloadsListQuery>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("downloads").await {
        return Err(WebError::NotFound(
            "Downloads plugin is disabled".to_string(),
        ));
    }
    let ctx = load_viewer_context(&state, &auth).await?;
    let all_cats = DownloadsRepo::list_categories(&state.pool).await?;
    let visible_cats: Vec<_> = all_cats
        .into_iter()
        .filter(|c| can_view_linked_board(c.linked_board_id, &ctx.allowed_boards))
        .collect();

    if let Some(cid) = q.category
        && !visible_cats.iter().any(|c| c.id == cid)
    {
        return Err(WebError::NotFound("Category not found".to_string()));
    }

    let sort = match q.sort.as_deref() {
        Some("downloads") => "downloads",
        Some("title") => "title",
        _ => "latest",
    };

    let resources = DownloadsRepo::list_resources_rbac(
        &state.pool,
        &ctx.allowed_boards,
        q.category,
        q.q.as_deref(),
        sort,
        50,
        0,
    )
    .await?;

    let cats_vm: Vec<serde_json::Value> = visible_cats
        .iter()
        .map(|c| {
            serde_json::json!({
                "id": c.id,
                "name": c.name,
                "description": c.description,
                "active": q.category == Some(c.id),
                "url": state.urls.url_for(&format!("/plugins/downloads?category={}", c.id)),
            })
        })
        .collect();

    let res_vm: Vec<serde_json::Value> = resources
        .into_iter()
        .map(|r| {
            serde_json::json!({
                "id": r.id,
                "title": r.title,
                "tagline": r.tagline,
                "url": state.urls.url_for(&format!("/plugins/downloads/{}", r.id)),
                "category_name": r.category_name,
                "author_name": r.author_name,
                "latest_version": r.latest_version,
                "download_count": r.download_count,
                "discussion_url": r.discussion_topic_id.map(|tid| state.urls.url_for(&format!("/topics/{tid}"))),
                "updated_label": fmt_time(r.updated_at).1,
            })
        })
        .collect();

    let can_upload = auth
        .session
        .as_ref()
        .is_some_and(|s| can_upload_downloads(&ctx, s))
        && !visible_cats.is_empty();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/downloads_index.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Downloads & Resources".to_string() },
            "theme": theme,
            "page_title": "Downloads & Resources",
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
            "viewer_is_staff": auth.session.as_ref().is_some_and(|s| s.identity.is_staff || s.identity.is_admin),
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "categories": cats_vm,
            "active_category": q.category,
            "resources": res_vm,
            "sort": sort,
            "search_q": q.q.unwrap_or_default(),
            "can_upload": can_upload,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn downloads_new_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("downloads").await {
        return Err(WebError::NotFound(
            "Downloads plugin is disabled".to_string(),
        ));
    }
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    if !can_upload_downloads(&ctx, sess) {
        return Err(WebError::Forbidden(
            "You do not have permission to submit downloads.".to_string(),
        ));
    }
    let cats: Vec<serde_json::Value> = DownloadsRepo::list_categories(&state.pool)
        .await?
        .into_iter()
        .filter(|c| can_view_linked_board(c.linked_board_id, &ctx.allowed_boards))
        .map(|c| serde_json::json!({ "id": c.id, "name": c.name }))
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/downloads_new.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Submit Resource".to_string() },
            "theme": theme,
            "page_title": "Submit New Resource",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "viewer_is_staff": sess.identity.is_staff || sess.identity.is_admin,
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "categories": cats,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn downloads_new_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("downloads").await {
        return Err(WebError::NotFound(
            "Downloads plugin is disabled".to_string(),
        ));
    }
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    if !can_upload_downloads(&ctx, sess) {
        return Err(WebError::Forbidden(
            "You do not have permission to submit downloads.".to_string(),
        ));
    }

    let mut csrf: Option<String> = None;
    let mut category_id: i64 = 0;
    let mut title = String::new();
    let mut tagline = String::new();
    let mut description_raw = String::new();
    let mut version_label = "1.0.0".to_string();
    let mut changelog_raw = "Initial release".to_string();
    let mut file_name = "resource.bin".to_string();
    let mut file_mime = "application/octet-stream".to_string();
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut shot_bytes: Option<Vec<u8>> = None;
    let mut shot_name = "screenshot.png".to_string();

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| WebError::BadRequest(format!("Invalid multipart form: {e}")))?
    {
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            if let Some(fnm) = field.file_name() {
                file_name = sanitize_download_filename(fnm);
            }
            if let Some(ct) = field.content_type() {
                file_mime = ct.to_string();
            }
            let data = field
                .bytes()
                .await
                .map_err(|e| WebError::BadRequest(format!("Failed reading upload: {e}")))?;
            if !data.is_empty() {
                if data.len() > MAX_DOWNLOAD_FILE_BYTES {
                    return Err(WebError::BadRequest(
                        "Resource file exceeds 50 MB limit.".to_string(),
                    ));
                }
                file_bytes = Some(data.to_vec());
            }
        } else if name == "screenshot" {
            if let Some(fnm) = field.file_name() {
                shot_name = sanitize_download_filename(fnm);
            }
            let data = field
                .bytes()
                .await
                .map_err(|e| WebError::BadRequest(format!("Failed reading screenshot: {e}")))?;
            if !data.is_empty() {
                if data.len() > MAX_SCREENSHOT_BYTES {
                    return Err(WebError::BadRequest(
                        "Screenshot exceeds 6 MB limit.".to_string(),
                    ));
                }
                shot_bytes = Some(data.to_vec());
            }
        } else {
            let val = field.text().await.unwrap_or_default();
            match name.as_str() {
                "_csrf" => csrf = Some(val),
                "category_id" => category_id = val.trim().parse::<i64>().unwrap_or(0),
                "title" => title = val,
                "tagline" => tagline = val,
                "description_raw" => description_raw = val,
                "version_label" if !val.trim().is_empty() => {
                    version_label = val.trim().chars().take(40).collect();
                }
                "changelog_raw" if !val.trim().is_empty() => {
                    changelog_raw = val;
                }
                _ => {}
            }
        }
    }

    verify_csrf(&state, &headers, sess, csrf.as_deref())?;

    if title.trim().is_empty() || title.trim().len() > 140 {
        return Err(WebError::BadRequest(
            "Resource title must be 1..140 characters.".to_string(),
        ));
    }
    let Some(cat) = DownloadsRepo::get_category(&state.pool, category_id).await? else {
        return Err(WebError::BadRequest("Invalid category.".to_string()));
    };
    if !can_view_linked_board(cat.linked_board_id, &ctx.allowed_boards) {
        return Err(WebError::Forbidden(
            "You do not have access to this category.".to_string(),
        ));
    }
    if let Some(bid) = cat.linked_board_id
        && !ctx
            .evaluator()
            .can_board(Some(&sess.identity), "topic.create", BoardId(bid))
    {
        return Err(WebError::Forbidden(
            "You do not have permission to submit resources in this board.".to_string(),
        ));
    }
    let Some(raw_file) = file_bytes else {
        return Err(WebError::BadRequest(
            "A resource file upload is required.".to_string(),
        ));
    };

    let digest = Sha256::digest(&raw_file).to_vec();
    let hex_hash = hex::encode(&digest);
    let storage_key = format!(
        "plg_downloads/{}/{}_{}",
        &hex_hash[0..2],
        &hex_hash[0..16],
        file_name
    );
    let size_bytes = i64::try_from(raw_file.len()).unwrap_or(0);
    state
        .blob_store
        .put(&storage_key, Bytes::from(raw_file))
        .await
        .map_err(|e| WebError::Internal(format!("Storage write failed: {e}")))?;

    let slug = slugify(&title);
    let (resource_id, _ver) = DownloadsRepo::create_resource_with_version(
        &state.pool,
        NewDownloadResourceInput {
            category_id: cat.id,
            author_id: sess.user.user_id(),
            title: &title,
            slug: &slug,
            tagline: &tagline,
            description_raw: &description_raw,
            discussion_topic_id: None,
            version_label: &version_label,
            changelog_raw: &changelog_raw,
            filename: &file_name,
            mime_type: &file_mime,
            size_bytes,
            sha256: &digest,
            storage_key: &storage_key,
        },
    )
    .await?;

    // Optional EXIF-stripped screenshot
    if let Some(raw_shot) = shot_bytes
        && let Some((mime, ext)) = detect_mirrorable_image_mime(&raw_shot)
    {
        let stripped = strip_image_metadata(mime, &raw_shot);
        let shot_hash = hex::encode(Sha256::digest(&stripped));
        let shot_key = format!(
            "plg_downloads/screenshots/{}/{resource_id}_{}.{ext}",
            &shot_hash[0..2],
            &shot_hash[0..16]
        );
        let shot_size = i64::try_from(stripped.len()).unwrap_or(0);
        if state
            .blob_store
            .put(&shot_key, Bytes::from(stripped))
            .await
            .is_ok()
        {
            let _ = DownloadsRepo::add_screenshot(
                &state.pool,
                resource_id,
                &shot_name,
                mime,
                shot_size,
                &shot_key,
                "",
            )
            .await;
        }
    }

    // Automatically create a linked discussion topic in `cat.linked_board_id` when configured!
    if let Some(linked_bid) = cat.linked_board_id {
        let resource_url = state
            .urls
            .url_for(&format!("/plugins/downloads/{resource_id}"));
        let topic_body = format!(
            "**{}** (`{}`)\n\n{}\n\n[View & Download Resource]({})",
            title.trim(),
            version_label.trim(),
            if tagline.trim().is_empty() {
                description_raw.trim()
            } else {
                tagline.trim()
            },
            resource_url
        );
        if let Ok((topic, _)) = ForumRepo::create_topic(
            &state.pool,
            CreateTopicInput {
                board_id: BoardId(linked_bid),
                prefix_id: None,
                author_id: sess.user.user_id(),
                author_name_snapshot: sess.user.display_name.clone(),
                title: format!("[Resource] {}", title.trim()),
                slug: slugify(&format!("resource-{}", title.trim())),
                body_raw: topic_body,
                body_format: BodyFormat::Markdown,
                is_approved: true,
                ip_addr: Some(IpNetwork::from(client_ip)),
                ts_config: ctx.settings.search_ts_config.clone(),
            },
        )
        .await
        {
            let _ =
                DownloadsRepo::set_discussion_topic(&state.pool, resource_id, TopicId(topic.id))
                    .await;
        }
    }

    Ok(Redirect::to(
        &state
            .urls
            .url_for(&format!("/plugins/downloads/{resource_id}")),
    )
    .into_response())
}

pub async fn downloads_detail_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Path(resource_id): Path<i64>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("downloads").await {
        return Err(WebError::NotFound(
            "Downloads plugin is disabled".to_string(),
        ));
    }
    let ctx = load_viewer_context(&state, &auth).await?;
    let Some(res) = DownloadsRepo::get_resource(&state.pool, resource_id).await? else {
        return Err(WebError::NotFound("Resource not found".to_string()));
    };
    if !can_view_linked_board(res.linked_board_id, &ctx.allowed_boards) {
        return Err(WebError::NotFound("Resource not found".to_string()));
    }

    let (versions, screenshots) = tokio::try_join!(
        DownloadsRepo::list_versions(&state.pool, resource_id),
        DownloadsRepo::list_screenshots(&state.pool, resource_id),
    )?;

    let versions_vm: Vec<serde_json::Value> = versions
        .into_iter()
        .map(|v| {
            serde_json::json!({
                "id": v.id,
                "version_label": v.version_label,
                "changelog_html": v.changelog_html,
                "filename": v.filename,
                "size_label": human_size(v.size_bytes),
                "sha256_hex": hex::encode(&v.sha256),
                "download_count": v.download_count,
                "download_url": state.urls.url_for(&format!("/plugins/downloads/{}/versions/{}/download", res.id, v.id)),
                "created_label": fmt_time(v.created_at).1,
            })
        })
        .collect();

    let shots_vm: Vec<serde_json::Value> = screenshots
        .into_iter()
        .map(|s| {
            serde_json::json!({
                "id": s.id,
                "filename": s.filename,
                "caption": s.caption,
                "url": state.urls.url_for(&format!("/plugins/downloads/screenshots/{}", s.id)),
            })
        })
        .collect();

    let can_manage = auth
        .session
        .as_ref()
        .is_some_and(|s| s.user.id == res.author_id || s.identity.is_admin || s.identity.is_staff);
    let discussion_url = res
        .discussion_topic_id
        .map(|tid| state.urls.url_for(&format!("/topics/{tid}")));

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/downloads_detail.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: res.category_name.clone() },
            "theme": theme,
            "page_title": res.title,
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
            "viewer_is_staff": auth.session.as_ref().is_some_and(|s| s.identity.is_staff || s.identity.is_admin),
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "resource": {
                "id": res.id,
                "title": res.title,
                "tagline": res.tagline,
                "category_name": res.category_name,
                "author_name": res.author_name,
                "description_html": res.description_html,
                "latest_version": res.latest_version,
                "download_count": res.download_count,
                "updated_label": fmt_time(res.updated_at).1,
                "discussion_url": discussion_url,
            },
            "versions": versions_vm,
            "screenshots": shots_vm,
            "can_manage": can_manage,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn downloads_add_version_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(resource_id): Path<i64>,
    mut multipart: Multipart,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("downloads").await {
        return Err(WebError::NotFound(
            "Downloads plugin is disabled".to_string(),
        ));
    }
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    let Some(res) = DownloadsRepo::get_resource(&state.pool, resource_id).await? else {
        return Err(WebError::NotFound("Resource not found".to_string()));
    };
    if sess.user.id != res.author_id && !sess.identity.is_admin && !sess.identity.is_staff {
        return Err(WebError::Forbidden(
            "Only the resource author or staff can upload a new version.".to_string(),
        ));
    }

    let mut csrf: Option<String> = None;
    let mut version_label = String::new();
    let mut changelog_raw = String::new();
    let mut file_name = "resource.bin".to_string();
    let mut file_mime = "application/octet-stream".to_string();
    let mut file_bytes: Option<Vec<u8>> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| WebError::BadRequest(format!("Invalid multipart form: {e}")))?
    {
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            if let Some(fnm) = field.file_name() {
                file_name = sanitize_download_filename(fnm);
            }
            if let Some(ct) = field.content_type() {
                file_mime = ct.to_string();
            }
            let data = field
                .bytes()
                .await
                .map_err(|e| WebError::BadRequest(format!("Failed reading upload: {e}")))?;
            if !data.is_empty() {
                if data.len() > MAX_DOWNLOAD_FILE_BYTES {
                    return Err(WebError::BadRequest(
                        "File exceeds 50 MB limit.".to_string(),
                    ));
                }
                file_bytes = Some(data.to_vec());
            }
        } else {
            let val = field.text().await.unwrap_or_default();
            match name.as_str() {
                "_csrf" => csrf = Some(val),
                "version_label" => version_label = val.trim().chars().take(40).collect(),
                "changelog_raw" => changelog_raw = val,
                _ => {}
            }
        }
    }

    verify_csrf(&state, &headers, sess, csrf.as_deref())?;
    if version_label.is_empty() {
        return Err(WebError::BadRequest(
            "Version label is required.".to_string(),
        ));
    }
    let Some(raw_file) = file_bytes else {
        return Err(WebError::BadRequest("File upload is required.".to_string()));
    };

    let digest = Sha256::digest(&raw_file).to_vec();
    let hex_hash = hex::encode(&digest);
    let storage_key = format!(
        "plg_downloads/{}/{}_{}",
        &hex_hash[0..2],
        &hex_hash[0..16],
        file_name
    );
    let size_bytes = i64::try_from(raw_file.len()).unwrap_or(0);
    state
        .blob_store
        .put(&storage_key, Bytes::from(raw_file))
        .await
        .map_err(|e| WebError::Internal(format!("Storage write failed: {e}")))?;

    DownloadsRepo::add_version(
        &state.pool,
        NewDownloadVersionInput {
            resource_id,
            uploader_id: sess.user.user_id(),
            version_label: &version_label,
            changelog_raw: &changelog_raw,
            filename: &file_name,
            mime_type: &file_mime,
            size_bytes,
            sha256: &digest,
            storage_key: &storage_key,
        },
    )
    .await?;

    Ok(Redirect::to(
        &state
            .urls
            .url_for(&format!("/plugins/downloads/{resource_id}")),
    )
    .into_response())
}

pub async fn downloads_add_screenshot_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(resource_id): Path<i64>,
    mut multipart: Multipart,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("downloads").await {
        return Err(WebError::NotFound(
            "Downloads plugin is disabled".to_string(),
        ));
    }
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    let Some(res) = DownloadsRepo::get_resource(&state.pool, resource_id).await? else {
        return Err(WebError::NotFound("Resource not found".to_string()));
    };
    if sess.user.id != res.author_id && !sess.identity.is_admin && !sess.identity.is_staff {
        return Err(WebError::Forbidden(
            "Only the resource author or staff can add screenshots.".to_string(),
        ));
    }

    let mut csrf: Option<String> = None;
    let mut caption = String::new();
    let mut shot_name = "screenshot.png".to_string();
    let mut shot_bytes: Option<Vec<u8>> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| WebError::BadRequest(format!("Invalid multipart form: {e}")))?
    {
        let name = field.name().unwrap_or("").to_string();
        if name == "screenshot" {
            if let Some(fnm) = field.file_name() {
                shot_name = sanitize_download_filename(fnm);
            }
            let data = field
                .bytes()
                .await
                .map_err(|e| WebError::BadRequest(format!("Failed reading image: {e}")))?;
            if !data.is_empty() {
                if data.len() > MAX_SCREENSHOT_BYTES {
                    return Err(WebError::BadRequest(
                        "Screenshot exceeds 6 MB limit.".to_string(),
                    ));
                }
                shot_bytes = Some(data.to_vec());
            }
        } else {
            let val = field.text().await.unwrap_or_default();
            match name.as_str() {
                "_csrf" => csrf = Some(val),
                "caption" => caption = val,
                _ => {}
            }
        }
    }

    verify_csrf(&state, &headers, sess, csrf.as_deref())?;
    let Some(raw_shot) = shot_bytes else {
        return Err(WebError::BadRequest(
            "Screenshot image required.".to_string(),
        ));
    };
    let Some((mime, ext)) = detect_mirrorable_image_mime(&raw_shot) else {
        return Err(WebError::BadRequest(
            "Screenshot must be a valid JPEG, PNG, WebP, or GIF image.".to_string(),
        ));
    };
    let stripped = strip_image_metadata(mime, &raw_shot);
    let shot_hash = hex::encode(Sha256::digest(&stripped));
    let shot_key = format!(
        "plg_downloads/screenshots/{}/{resource_id}_{}.{ext}",
        &shot_hash[0..2],
        &shot_hash[0..16]
    );
    let shot_size = i64::try_from(stripped.len()).unwrap_or(0);
    state
        .blob_store
        .put(&shot_key, Bytes::from(stripped))
        .await
        .map_err(|e| WebError::Internal(format!("Storage write failed: {e}")))?;

    DownloadsRepo::add_screenshot(
        &state.pool,
        resource_id,
        &shot_name,
        mime,
        shot_size,
        &shot_key,
        &caption,
    )
    .await?;

    Ok(Redirect::to(
        &state
            .urls
            .url_for(&format!("/plugins/downloads/{resource_id}")),
    )
    .into_response())
}

pub async fn downloads_file_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path((resource_id, version_id)): Path<(i64, i64)>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("downloads").await {
        return Err(WebError::NotFound(
            "Downloads plugin is disabled".to_string(),
        ));
    }
    let ctx = load_viewer_context(&state, &auth).await?;
    let Some(res) = DownloadsRepo::get_resource(&state.pool, resource_id).await? else {
        return Err(WebError::NotFound("Resource not found".to_string()));
    };
    if !can_view_linked_board(res.linked_board_id, &ctx.allowed_boards) {
        return Err(WebError::NotFound("Resource not found".to_string()));
    }
    let Some(ver) = DownloadsRepo::get_version(&state.pool, resource_id, version_id).await? else {
        return Err(WebError::NotFound("Version not found".to_string()));
    };

    let _ = DownloadsRepo::record_download(&state.pool, resource_id, version_id).await;

    let safe_name = sanitize_download_filename(&ver.filename);

    // Support short-lived S3 presigned offload when configured, else stream directly from BlobStore.
    if let Ok(Some(presigned)) = state
        .blob_store
        .presign_get(
            &ver.storage_key,
            std::time::Duration::from_secs(120),
            Some(&safe_name),
        )
        .await
    {
        return Ok(Redirect::to(&presigned).into_response());
    }

    let Some(data) = state
        .blob_store
        .get(&ver.storage_key)
        .await
        .map_err(|_| WebError::NotFound("Resource file missing from storage".to_string()))?
    else {
        return Err(WebError::NotFound(
            "Resource file missing from storage".to_string(),
        ));
    };

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, cd);
    }
    Ok((StatusCode::OK, headers, data).into_response())
}

pub async fn downloads_screenshot_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(screenshot_id): Path<i64>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("downloads").await {
        return Err(WebError::NotFound(
            "Downloads plugin is disabled".to_string(),
        ));
    }
    let ctx = load_viewer_context(&state, &auth).await?;
    let Some(shot) = DownloadsRepo::get_screenshot(&state.pool, screenshot_id).await? else {
        return Err(WebError::NotFound("Screenshot not found".to_string()));
    };
    let Some(res) = DownloadsRepo::get_resource(&state.pool, shot.resource_id).await? else {
        return Err(WebError::NotFound("Screenshot not found".to_string()));
    };
    if !can_view_linked_board(res.linked_board_id, &ctx.allowed_boards) {
        return Err(WebError::NotFound("Screenshot not found".to_string()));
    }
    let Some(data) = state
        .blob_store
        .get(&shot.storage_key)
        .await
        .map_err(|_| WebError::NotFound("Screenshot missing from storage".to_string()))?
    else {
        return Err(WebError::NotFound(
            "Screenshot missing from storage".to_string(),
        ));
    };

    let mut headers = HeaderMap::new();
    if let Ok(ct) = HeaderValue::from_str(&shot.mime_type) {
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

pub async fn downloads_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(resource_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfForm>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("downloads").await {
        return Err(WebError::NotFound(
            "Downloads plugin is disabled".to_string(),
        ));
    }
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let Some(res) = DownloadsRepo::get_resource(&state.pool, resource_id).await? else {
        return Err(WebError::NotFound("Resource not found".to_string()));
    };
    if sess.user.id != res.author_id && !sess.identity.is_admin && !sess.identity.is_staff {
        return Err(WebError::Forbidden(
            "Only the author or staff can delete this resource.".to_string(),
        ));
    }
    DownloadsRepo::soft_delete_resource(&state.pool, resource_id).await?;
    Ok(Redirect::to(&state.urls.url_for("/plugins/downloads")).into_response())
}

pub async fn admin_downloads_get(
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
    let plugin_enabled = state.is_plugin_enabled("downloads").await;
    let categories = DownloadsRepo::list_categories(&state.pool).await?;
    let boards: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, name FROM boards ORDER BY sort_order ASC, id ASC")
            .fetch_all(&state.pool)
            .await
            .map_err(bw_db::error::DbError::from)?;

    let board_name = |bid: Option<i64>| -> String {
        match bid {
            None => "Global (Public / Members)".to_string(),
            Some(id) => boards
                .iter()
                .find(|(b, _)| *b == id)
                .map_or_else(|| format!("Board #{id}"), |(_, n)| n.clone()),
        }
    };

    let cats_vm: Vec<serde_json::Value> = categories
        .into_iter()
        .map(|c| {
            serde_json::json!({
                "id": c.id,
                "name": c.name,
                "slug": c.slug,
                "description": c.description,
                "board_label": board_name(c.linked_board_id),
                "sort_order": c.sort_order,
            })
        })
        .collect();
    let boards_vm: Vec<serde_json::Value> = boards
        .into_iter()
        .map(|(id, name)| serde_json::json!({ "id": id, "name": name }))
        .collect();

    let theme = admin_theme(&state, &ctx, &auth);
    let html = state.themes.load().render(
        "default",
        "pages/admin_plugin_downloads.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Downloads Directory".to_string() },
            "theme": theme,
            "page_title": "Plugin — Downloads & Resource Directory",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "plugin_enabled": plugin_enabled,
            "categories": cats_vm,
            "boards": boards_vm,
            "flash_msg": q.msg,
            "flash_err": q.err,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_downloads_category_create_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<AdminDownloadCategoryForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_session(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let name = form.name.trim();
    if name.is_empty() || name.len() > 100 {
        return Err(WebError::BadRequest(
            "Category name must be 1..100 characters.".to_string(),
        ));
    }
    let linked_board = match form.linked_board_id {
        Some(bid) if bid > 0 => {
            if ForumRepo::get_board(&state.pool, BoardId(bid))
                .await?
                .is_none()
            {
                return Err(WebError::BadRequest("Linked board not found.".to_string()));
            }
            Some(BoardId(bid))
        }
        _ => None,
    };
    let slug = slugify(name);
    let created = DownloadsRepo::create_category(
        &state.pool,
        name,
        &slug,
        form.description.as_deref().unwrap_or(""),
        linked_board,
        form.sort_order.unwrap_or(0),
    )
    .await?;

    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.plugin.downloads.category.create",
        "plg_downloads_categories",
        Some(created.id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "name": created.name, "linked_board_id": created.linked_board_id }),
    )
    .await?;

    Ok(Redirect::to(
        &state
            .urls
            .url_for("/admin/plugins/downloads?msg=Category+created"),
    )
    .into_response())
}

pub async fn admin_downloads_category_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(cat_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_session(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    DownloadsRepo::delete_category(&state.pool, cat_id).await?;
    Ok(Redirect::to(
        &state
            .urls
            .url_for("/admin/plugins/downloads?msg=Category+deleted"),
    )
    .into_response())
}
