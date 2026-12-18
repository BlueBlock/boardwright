//! v1.5.9 Phase 3 HTTP handlers:
//! - Built-in SEO (`BP-055`): RBAC-safe `/robots.txt`, `/sitemap.xml`, `/sitemap-topics-{page}.xml`
//! - Custom Markdown Pages & Admin Nav Menu Editor (`BP-056`): `/pages/{slug}`, `/admin/pages`, `/admin/nav/update`

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use bw_bbcode::{RenderContext, render_markdown};
use bw_core::types::BoardId;
use bw_db::forum::ForumRepo;
use bw_db::moderation::AuditRepo;
use bw_db::settings::SettingsRepo;
use bw_db::v159_pages::{CustomNavLink, CustomPagesRepo, NavMenuConfig};
use serde::Deserialize;
use sqlx::types::ipnetwork::IpNetwork;

use crate::auth_middleware::{AuthContext, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::error::WebError;
use crate::forum_handlers::{SiteChrome, load_viewer_context, resolve_page_theme, resource_path};
use crate::security_headers::CspNonce;
use crate::state::AppState;

fn require_admin(
    auth: &AuthContext,
) -> Result<&crate::auth_middleware::AuthenticatedSession, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Administrator access required".to_string(),
        ));
    }
    Ok(sess)
}

fn xml_esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn abs_url(state: &AppState, rel: &str) -> String {
    format!(
        "{}{}",
        state.urls.public_url.trim_end_matches('/'),
        state.urls.url_for(rel)
    )
}

// ---------------------------------------------------------------------------
// BP-055: Dynamic /robots.txt & RBAC-safe /sitemap.xml
// ---------------------------------------------------------------------------

pub async fn robots_txt_get(State(state): State<AppState>) -> Result<Response, WebError> {
    let allow_guest = state.allow_guest_access.load(Ordering::Relaxed);
    let body = if !allow_guest {
        "User-agent: *\nDisallow: /\n".to_string()
    } else {
        let settings = SettingsRepo::load_all(&state.pool).await?;
        let base = state.urls.base_path.trim_end_matches('/');
        let mut out = format!(
            "User-agent: *\n\
             Disallow: {base}/admin\n\
             Disallow: {base}/mod\n\
             Disallow: {base}/login\n\
             Disallow: {base}/register\n\
             Disallow: {base}/search\n\
             Disallow: {base}/messages\n\
             Disallow: {base}/settings\n\
             Disallow: {base}/api/\n\
             Sitemap: {}\n",
            abs_url(&state, "/sitemap.xml")
        );
        let extra = settings.seo_robots_txt.trim();
        if !extra.is_empty() {
            out.push('\n');
            out.push_str(extra);
            out.push('\n');
        }
        out
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    Ok((StatusCode::OK, headers, body).into_response())
}

pub async fn sitemap_xml_get(State(state): State<AppState>) -> Result<Response, WebError> {
    if !state.allow_guest_access.load(Ordering::Relaxed) {
        return Err(WebError::NotFound(
            "Sitemap disabled in Private Forum Mode".to_string(),
        ));
    }
    let snap = bw_db::rbac::RbacRepo::load_permission_snapshot(&state.pool).await?;
    let eval = bw_core::rbac::PermissionEvaluator::new(&snap);
    let (_, boards) = ForumRepo::list_categories_and_boards(&state.pool).await?;
    let guest_boards: Vec<_> = boards
        .into_iter()
        .filter(|b| b.redirect_url.is_none() && eval.can_board(None, "board.view", BoardId(b.id)))
        .collect();
    let guest_board_ids: Vec<i64> = guest_boards.iter().map(|b| b.id).collect();

    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n",
    );
    xml.push_str(&format!(
        "  <url><loc>{}</loc><changefreq>hourly</changefreq></url>\n",
        xml_esc(&abs_url(&state, "/"))
    ));

    for b in &guest_boards {
        let loc = abs_url(&state, &resource_path("boards", b.id, &b.slug));
        xml.push_str(&format!(
            "  <url><loc>{}</loc><changefreq>daily</changefreq></url>\n",
            xml_esc(&loc)
        ));
    }

    // Include public custom pages when enabled
    let settings = SettingsRepo::load_all(&state.pool).await?;
    if settings.feature_custom_pages {
        let pages = CustomPagesRepo::list_all(&state.pool)
            .await
            .unwrap_or_default();
        for p in pages.into_iter().filter(|p| p.visibility == "public") {
            let loc = abs_url(&state, &format!("/pages/{}", p.slug));
            xml.push_str(&format!(
                "  <url><loc>{}</loc><lastmod>{}</lastmod></url>\n",
                xml_esc(&loc),
                p.updated_at.format("%Y-%m-%d")
            ));
        }
    }

    if !guest_board_ids.is_empty() {
        let topics: Vec<(i64, String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
            "SELECT id, slug, COALESCE(last_post_at, created_at)
             FROM topics
             WHERE board_id = ANY($1)
               AND is_approved = TRUE
               AND deleted_at IS NULL
             ORDER BY COALESCE(last_post_at, created_at) DESC, id DESC
             LIMIT 1000",
        )
        .bind(&guest_board_ids)
        .fetch_all(&state.pool)
        .await
        .map_err(bw_db::error::DbError::from)?;

        for (tid, slug, lastmod) in topics {
            let loc = abs_url(&state, &resource_path("topics", tid, &slug));
            xml.push_str(&format!(
                "  <url><loc>{}</loc><lastmod>{}</lastmod></url>\n",
                xml_esc(&loc),
                lastmod.format("%Y-%m-%d")
            ));
        }
    }

    xml.push_str("</urlset>\n");
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    Ok((StatusCode::OK, headers, xml).into_response())
}

pub async fn sitemap_topics_page_get(
    State(state): State<AppState>,
    Path(page_raw): Path<String>,
) -> Result<Response, WebError> {
    if !state.allow_guest_access.load(Ordering::Relaxed) {
        return Err(WebError::NotFound(
            "Sitemap disabled in Private Forum Mode".to_string(),
        ));
    }
    let page: i64 = page_raw
        .trim_end_matches(".xml")
        .parse::<i64>()
        .map_err(|_| WebError::NotFound("Invalid sitemap page".to_string()))?;
    let page_num = page.max(1);
    let offset = (page_num - 1).saturating_mul(1000);
    let snap = bw_db::rbac::RbacRepo::load_permission_snapshot(&state.pool).await?;
    let eval = bw_core::rbac::PermissionEvaluator::new(&snap);
    let (_, boards) = ForumRepo::list_categories_and_boards(&state.pool).await?;
    let guest_board_ids: Vec<i64> = boards
        .into_iter()
        .filter(|b| b.redirect_url.is_none() && eval.can_board(None, "board.view", BoardId(b.id)))
        .map(|b| b.id)
        .collect();

    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n",
    );
    if !guest_board_ids.is_empty() {
        let topics: Vec<(i64, String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
            "SELECT id, slug, COALESCE(last_post_at, created_at)
             FROM topics
             WHERE board_id = ANY($1)
               AND is_approved = TRUE
               AND deleted_at IS NULL
             ORDER BY COALESCE(last_post_at, created_at) DESC, id DESC
             LIMIT 1000 OFFSET $2",
        )
        .bind(&guest_board_ids)
        .bind(offset)
        .fetch_all(&state.pool)
        .await
        .map_err(bw_db::error::DbError::from)?;
        for (tid, slug, lastmod) in topics {
            let loc = abs_url(&state, &resource_path("topics", tid, &slug));
            xml.push_str(&format!(
                "  <url><loc>{}</loc><lastmod>{}</lastmod></url>\n",
                xml_esc(&loc),
                lastmod.format("%Y-%m-%d")
            ));
        }
    }
    xml.push_str("</urlset>\n");
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    Ok((StatusCode::OK, headers, xml).into_response())
}

// ---------------------------------------------------------------------------
// BP-056: Custom Markdown Pages (`/pages/{slug}`) & Admin Nav Editor
// ---------------------------------------------------------------------------

pub async fn custom_page_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Path(slug): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.settings.feature_custom_pages {
        return Err(WebError::NotFound("Page not found".to_string()));
    }
    let Some(page) = CustomPagesRepo::get_by_slug(&state.pool, &slug).await? else {
        return Err(WebError::NotFound("Page not found".to_string()));
    };

    let is_auth = auth.session.is_some();
    let is_staff = auth
        .session
        .as_ref()
        .is_some_and(|s| s.identity.is_staff || s.identity.is_admin);
    match page.visibility.as_str() {
        "members_only" if !is_auth => {
            return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
        }
        "staff_only" if !is_staff => {
            return Err(WebError::Forbidden("Staff access required.".to_string()));
        }
        _ => {}
    }

    let theme = resolve_page_theme(
        &state,
        &ctx,
        &auth,
        params.get("preview_theme").map(String::as_str),
        params.get("preview_scheme").map(String::as_str),
        None,
    );
    let tid = theme.id.clone();
    let is_public_seo =
        state.allow_guest_access.load(Ordering::Relaxed) && page.visibility == "public";
    let seo_meta = if is_public_seo {
        Some(serde_json::json!({
            "canonical_url": abs_url(&state, &format!("/pages/{}", page.slug)),
            "description": page.body_raw.chars().take(160).collect::<String>(),
            "og_type": "article",
            "json_ld": serde_json::Value::Null,
        }))
    } else {
        None
    };

    let html = state.themes.load().render(
        &tid,
        "pages/custom_page.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: page.title.clone() },
            "theme": theme,
            "page_title": page.title,
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map(|s| s.csrf_token.as_str()).unwrap_or(""),
            "viewer_authenticated": is_auth,
            "viewer_is_staff": is_staff,
            "viewer_is_admin": auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
            "unread_badge": ctx.unread_badge,
            "seo": seo_meta,
            "page": {
                "id": page.id,
                "slug": page.slug,
                "title": page.title,
                "body_html": page.body_html_cache,
                "visibility": page.visibility,
                "updated_label": page.updated_at.format("%Y-%m-%d").to_string(),
            }
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_pages_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    let ctx = load_viewer_context(&state, &auth).await?;
    let pages = CustomPagesRepo::list_all(&state.pool).await?;
    let nav_cfg = CustomPagesRepo::load_nav_config(&state.pool).await?;

    let pages_vm: Vec<serde_json::Value> = pages
        .into_iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "slug": p.slug,
                "title": p.title,
                "body_raw": p.body_raw,
                "visibility": p.visibility,
                "pin_header": p.pin_header,
                "pin_footer": p.pin_footer,
                "sort_order": p.sort_order,
                "url": state.urls.url_for(&format!("/pages/{}", p.slug)),
            })
        })
        .collect();

    let links_lines = nav_cfg
        .custom_links
        .iter()
        .map(|l| {
            format!(
                "{}|{}|{}|{}",
                l.label,
                l.url,
                l.placement,
                if l.open_new_tab { "newtab" } else { "same" }
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/admin_pages.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Pages & Navigation".to_string() },
            "theme": theme,
            "page_title": "Admin — Pages & Navigation",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_staff": true,
            "viewer_is_admin": true,
            "unread_badge": ctx.unread_badge,
            "pages": pages_vm,
            "nav_links_text": links_lines,
            "hide_recent": nav_cfg.hidden_items.iter().any(|x| x == "recent"),
            "hide_search": nav_cfg.hidden_items.iter().any(|x| x == "search"),
            "hide_members": nav_cfg.hidden_items.iter().any(|x| x == "members"),
            "hide_watched": nav_cfg.hidden_items.iter().any(|x| x == "watched"),
            "feature_custom_pages": ctx.settings.feature_custom_pages,
        }),
    )?;
    Ok(Html(html).into_response())
}

#[derive(Debug, Deserialize)]
pub struct CustomPageForm {
    pub _csrf: Option<String>,
    pub slug: String,
    pub title: String,
    pub body_raw: String,
    pub visibility: Option<String>,
    pub pin_header: Option<String>,
    pub pin_footer: Option<String>,
    pub sort_order: Option<i32>,
}

pub async fn admin_page_create_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<CustomPageForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let body_html = {
        let rc = RenderContext {
            base_path: &state.urls.base_path,
            ..RenderContext::default()
        };
        render_markdown(&form.body_raw, &rc).html
    };
    let page = CustomPagesRepo::create_page(
        &state.pool,
        &form.slug,
        &form.title,
        &form.body_raw,
        &body_html,
        form.visibility.as_deref().unwrap_or("public"),
        form.pin_header.is_some(),
        form.pin_footer.is_some(),
        form.sort_order.unwrap_or(0),
    )
    .await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.page_created",
        "custom_page",
        Some(page.id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "slug": page.slug }),
    )
    .await;
    Ok(Redirect::to(&state.urls.url_for("/admin/pages")).into_response())
}

pub async fn admin_page_update_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(page_id): Path<i64>,
    axum::Form(form): axum::Form<CustomPageForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let body_html = {
        let rc = RenderContext {
            base_path: &state.urls.base_path,
            ..RenderContext::default()
        };
        render_markdown(&form.body_raw, &rc).html
    };
    CustomPagesRepo::update_page(
        &state.pool,
        page_id,
        &form.slug,
        &form.title,
        &form.body_raw,
        &body_html,
        form.visibility.as_deref().unwrap_or("public"),
        form.pin_header.is_some(),
        form.pin_footer.is_some(),
        form.sort_order.unwrap_or(0),
    )
    .await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.page_updated",
        "custom_page",
        Some(page_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "slug": form.slug }),
    )
    .await;
    Ok(Redirect::to(&state.urls.url_for("/admin/pages")).into_response())
}

#[derive(Debug, Deserialize)]
pub struct CsrfForm {
    pub _csrf: Option<String>,
}

pub async fn admin_page_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(page_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    CustomPagesRepo::delete_page(&state.pool, page_id).await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.page_deleted",
        "custom_page",
        Some(page_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({}),
    )
    .await;
    Ok(Redirect::to(&state.urls.url_for("/admin/pages")).into_response())
}

#[derive(Debug, Deserialize)]
pub struct AdminNavForm {
    pub _csrf: Option<String>,
    pub nav_links_text: Option<String>,
    pub hide_recent: Option<String>,
    pub hide_search: Option<String>,
    pub hide_members: Option<String>,
    pub hide_watched: Option<String>,
}

pub async fn admin_nav_update_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<AdminNavForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let mut custom_links = Vec::new();
    for line in form.nav_links_text.as_deref().unwrap_or("").lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        if parts.len() < 2 {
            continue;
        }
        let placement = parts.get(2).copied().unwrap_or("header").to_string();
        let open_new_tab = parts
            .get(3)
            .is_some_and(|s| s.eq_ignore_ascii_case("newtab") || s.eq_ignore_ascii_case("true"));
        custom_links.push(CustomNavLink {
            label: parts[0].to_string(),
            url: parts[1].to_string(),
            placement,
            open_new_tab,
        });
    }
    let mut hidden_items = Vec::new();
    if form.hide_recent.is_some() {
        hidden_items.push("recent".to_string());
    }
    if form.hide_search.is_some() {
        hidden_items.push("search".to_string());
    }
    if form.hide_members.is_some() {
        hidden_items.push("members".to_string());
    }
    if form.hide_watched.is_some() {
        hidden_items.push("watched".to_string());
    }

    let cfg = NavMenuConfig {
        custom_links,
        hidden_items,
    };
    CustomPagesRepo::save_nav_config(&state.pool, &cfg, Some(sess.user.user_id())).await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.nav_updated",
        "settings",
        None,
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "links": cfg.custom_links.len(), "hidden": cfg.hidden_items }),
    )
    .await;
    Ok(Redirect::to(&state.urls.url_for("/admin/pages")).into_response())
}
