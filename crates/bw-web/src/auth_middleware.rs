//! Session resolution, 2FA-enrollment gate, Layer-1 `PrivateForumGuard`, and dual CSRF verification.

use std::sync::atomic::Ordering;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bw_core::rbac::ViewerIdentity;
use bw_core::types::{AccountStatus, BoardId, TopicId, UserId};
use bw_db::auth::AuthRepo;
use bw_db::presence::{PresenceRepo, detect_spider_name};
use bw_db::rbac::RbacRepo;
use bw_db::users::{UserRecord, UserRepo};
use chrono::{Duration, Utc};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use url::Url;

use crate::client_ip::PeerIp;
use crate::error::WebError;
use crate::state::AppState;
use crate::url::AppUrl;

#[derive(Debug, Clone)]
pub struct AuthenticatedSession {
    pub user: UserRecord,
    pub identity: ViewerIdentity,
    pub session_id_hash: Vec<u8>,
    pub csrf_token: String,
    pub is_2fa_enrollment_only: bool,
    pub remember_me: bool,
}

#[derive(Debug, Clone, Default)]
pub struct AuthContext {
    pub session: Option<AuthenticatedSession>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieSameSite {
    Lax,
    Strict,
}

impl CookieSameSite {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Lax => "Lax",
            Self::Strict => "Strict",
        }
    }
}

/// Canonical session cookie name using RFC 6265bis prefixes when HTTPS is enabled:
/// - HTTPS + root path (`base_path == ""`): `__Host-bw_session` (host-only, `Secure`, `Path=/`)
/// - HTTPS + subpath (e.g. `/forum`): `__Secure-bw_session` (`Secure`, `Path=/forum/`)
/// - Plain HTTP (local dev): `bw_session`
#[must_use]
pub fn session_cookie_name(urls: &AppUrl) -> &'static str {
    if urls.is_https() {
        if urls.base_path.is_empty() {
            "__Host-bw_session"
        } else {
            "__Secure-bw_session"
        }
    } else {
        "bw_session"
    }
}

/// Short-lived pre-auth 2FA challenge cookie name with the same RFC 6265bis prefix policy.
#[must_use]
pub fn pending_2fa_cookie_name(urls: &AppUrl) -> &'static str {
    if urls.is_https() {
        if urls.base_path.is_empty() {
            "__Host-bw_2fa_pending"
        } else {
            "__Secure-bw_2fa_pending"
        }
    } else {
        "bw_2fa_pending"
    }
}

#[must_use]
pub fn sha256_bytes(raw: &str) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    hasher.finalize().to_vec()
}

/// Extracts up to `max_candidates` non-empty, deduplicated cookie values matching `name`.
#[must_use]
pub fn extract_cookies(headers: &HeaderMap, name: &str, max_candidates: usize) -> Vec<String> {
    let mut out = Vec::new();
    if max_candidates == 0 {
        return out;
    }
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let Some((k, v)) = pair.trim().split_once('=') else {
                continue;
            };
            if k.trim() == name {
                let cleaned = v.trim();
                if !cleaned.is_empty() && !out.iter().any(|seen: &String| seen == cleaned) {
                    out.push(cleaned.to_string());
                    if out.len() >= max_candidates {
                        return out;
                    }
                }
            }
        }
    }
    out
}

#[must_use]
pub fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    extract_cookies(headers, name, 1).into_iter().next()
}

/// Builds a strictly host-only (no `Domain=` attribute), `HttpOnly` `Set-Cookie` header value.
#[must_use]
pub fn build_set_cookie_with_same_site(
    urls: &AppUrl,
    name: &str,
    value: &str,
    max_age_secs: i64,
    same_site: CookieSameSite,
) -> String {
    let secure = if urls.is_https() { "; Secure" } else { "" };
    let clamped_max_age = max_age_secs.max(0);
    format!(
        "{name}={value}; Path={}; HttpOnly; SameSite={}; Max-Age={clamped_max_age}{secure}",
        urls.cookie_path(),
        same_site.as_str(),
    )
}

#[must_use]
pub fn build_set_cookie(urls: &AppUrl, name: &str, value: &str, max_age_secs: i64) -> String {
    build_set_cookie_with_same_site(urls, name, value, max_age_secs, CookieSameSite::Lax)
}

/// Builds a matching expiry `Set-Cookie` header with both `Max-Age=0` and `Expires` epoch.
#[must_use]
pub fn build_clear_cookie_with_same_site(
    urls: &AppUrl,
    name: &str,
    same_site: CookieSameSite,
) -> String {
    let secure = if urls.is_https() { "; Secure" } else { "" };
    format!(
        "{name}=; Path={}; HttpOnly; SameSite={}; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT{secure}",
        urls.cookie_path(),
        same_site.as_str(),
    )
}

#[must_use]
pub fn build_clear_cookie(urls: &AppUrl, name: &str) -> String {
    build_clear_cookie_with_same_site(urls, name, CookieSameSite::Lax)
}

/// Returns `true` if the response already emits a `Set-Cookie` header for `name`.
#[must_use]
pub fn response_sets_cookie(headers: &HeaderMap, name: &str) -> bool {
    headers.get_all(header::SET_COOKIE).iter().any(|val| {
        val.to_str()
            .ok()
            .and_then(|raw| raw.split(';').next())
            .and_then(|pair| pair.split_once('='))
            .is_some_and(|(k, _)| k.trim() == name)
    })
}

/// Extracts a bounded, control-character-free `User-Agent` string for session audit records.
#[must_use]
pub fn sanitize_user_agent(headers: &HeaderMap) -> String {
    let raw = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).take(256).collect();
    cleaned
}

/// Defense-in-depth same-origin check for unauthenticated state-changing auth forms
/// (e.g. `POST /login`, `POST /2fa`): rejects explicit cross-origin requests while permitting
/// non-browser clients that omit `Origin`/`Referer`.
pub fn verify_optional_same_origin(state: &AppState, headers: &HeaderMap) -> Result<(), WebError> {
    let expected_origin = Url::parse(&state.urls.public_url)
        .map_err(|_| WebError::Internal("invalid public_url".to_string()))?
        .origin()
        .ascii_serialization();

    let origin_header = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let referer_header = headers
        .get(header::REFERER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let url_source = match origin_header {
        Some(raw) if !raw.eq_ignore_ascii_case("null") => Some(raw),
        Some(_) => {
            if referer_header.is_none() {
                return Err(WebError::Forbidden(
                    "Invalid request origin; please reload and try again.".to_string(),
                ));
            }
            referer_header
        }
        None => referer_header,
    };

    if let Some(raw_src) = url_source {
        let Ok(parsed_src) = Url::parse(raw_src) else {
            return Err(WebError::Forbidden(
                "Invalid request origin; please reload and try again.".to_string(),
            ));
        };
        if parsed_src.origin().ascii_serialization() != expected_origin {
            return Err(WebError::Forbidden(
                "Cross-origin request rejected.".to_string(),
            ));
        }
    }
    Ok(())
}

/// Outer session resolver, 2FA-enrollment gate, and Layer 1 `PrivateForumGuard`.
pub async fn session_and_guard_middleware(
    State(state): State<AppState>,
    mut req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let peer_ip = req
        .extensions()
        .get::<PeerIp>()
        .map(|p| p.0)
        .or_else(|| {
            req.extensions()
                .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                .map(|ci| ci.0.ip())
        })
        .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    let client_ip = state.ip_resolver.resolve(peer_ip, req.headers());

    let cookie_name = session_cookie_name(&state.urls);
    let mut cleared_invalid_cookie = false;
    let mut refreshed_cookie: Option<String> = None;
    let mut auth_session: Option<AuthenticatedSession> = None;

    let candidate_tokens = extract_cookies(req.headers(), cookie_name, 3);
    if !candidate_tokens.is_empty() {
        for raw_token in candidate_tokens {
            let token_hash = sha256_bytes(&raw_token);
            if let Ok(Some(sess_rec)) =
                UserRepo::get_active_session_by_hash(&state.pool, &token_hash).await
            {
                let uid = UserId(sess_rec.user_id);
                let user_opt = UserRepo::find_by_id(&state.pool, uid).await.ok().flatten();
                let id_opt = RbacRepo::load_viewer_identity(&state.pool, uid)
                    .await
                    .ok()
                    .flatten();
                let ip_full_ban = AuthRepo::find_active_ban(
                    &state.pool,
                    Some(uid),
                    None,
                    Some(client_ip),
                    &["full"],
                )
                .await
                .ok()
                .flatten();

                if let (Some(user), Some(identity), None) = (user_opt, id_opt, ip_full_ban)
                    && user.account_status() == AccountStatus::Active
                    && !identity.has_full_ban
                {
                    // Write-amplification guard: refresh session expires_at and browser cookie
                    // Max-Age at most once per hour so active sessions survive up to hard_expires_at.
                    let now = Utc::now();
                    if now - sess_rec.last_seen_at > Duration::hours(1) {
                        let ttl = if sess_rec.remember_me {
                            Duration::days(30)
                        } else {
                            Duration::hours(24)
                        };
                        let new_expires = (now + ttl).min(sess_rec.hard_expires_at);
                        if UserRepo::touch_session(&state.pool, &token_hash, new_expires)
                            .await
                            .is_ok()
                        {
                            let remaining_secs = (new_expires - now).num_seconds().max(1);
                            refreshed_cookie = Some(build_set_cookie(
                                &state.urls,
                                cookie_name,
                                &raw_token,
                                remaining_secs,
                            ));
                        }
                    }

                    let csrf_token = URL_SAFE_NO_PAD.encode(&sess_rec.csrf_secret);
                    auth_session = Some(AuthenticatedSession {
                        user,
                        identity,
                        session_id_hash: token_hash,
                        csrf_token,
                        is_2fa_enrollment_only: sess_rec.is_2fa_enrollment_only,
                        remember_me: sess_rec.remember_me,
                    });
                    break;
                }
                let _ = UserRepo::delete_session(&state.pool, &token_hash).await;
                cleared_invalid_cookie = true;
                break;
            }
        }
        if auth_session.is_none() {
            cleared_invalid_cookie = true;
        }
    }

    let raw_uri_path = req.uri().path().to_string();
    let rel_path = strip_base_path(&raw_uri_path, &state.urls.base_path);
    let dev_switch_allowed = state.dev_switcher_enabled && rel_path == "/__dev/switch-user";
    let user_agent = req
        .headers()
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let is_partial_or_popover = req.uri().query().is_some_and(|q| {
        q.split('&')
            .any(|pair| pair == "partial=1" || pair == "popover=1")
    });
    let is_trackable_nav = *req.method() == Method::GET
        && !req.headers().contains_key("hx-request")
        && !is_partial_or_popover
        && is_presence_trackable_path(rel_path);

    // 0. Admin Maintenance Mode Gate (`BP-047`): returns 503 + Retry-After to non-admins
    // while keeping login, health probes, assets, and full admin access available.
    if !auth_session.as_ref().is_some_and(|s| s.identity.is_admin)
        && !dev_switch_allowed
        && !is_maintenance_allowlisted(rel_path)
        && let Ok((site_settings, _)) = state.load_site_metadata().await
        && site_settings.maintenance_mode
    {
        let escaped_title = escape_html_inline(&site_settings.site_name);
        let escaped_msg = escape_html_inline(&site_settings.maintenance_message);
        let login_href = escape_html_inline(&state.urls.url_for("/login"));
        let body = format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{escaped_title} — Maintenance</title><style>body{{font-family:system-ui,-apple-system,sans-serif;background:#0f172a;color:#e2e8f0;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;padding:20px;}}main{{max-width:520px;background:#1e293b;border:1px solid #334155;border-radius:8px;padding:28px;box-shadow:0 8px 24px rgba(0,0,0,.35);}}h1{{margin:0 0 12px;font-size:1.35rem;}}p{{margin:0 0 16px;line-height:1.5;color:#cbd5e1;}}a{{color:#60a5fa;text-decoration:none;}}a:hover{{text-decoration:underline;}}</style></head><body><main><h1>{escaped_title} — Scheduled Maintenance</h1><p>{escaped_msg}</p><p><small>Administrators may <a href=\"{login_href}\">sign in here</a>.</small></p></main></body></html>"
        );
        let mut res = (StatusCode::SERVICE_UNAVAILABLE, axum::response::Html(body)).into_response();
        res.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("300"));
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return res;
    }

    // 1. Restricted 2FA-enrollment-only session gate
    if let Some(ref sess) = auth_session
        && sess.is_2fa_enrollment_only
        && !dev_switch_allowed
        && !is_2fa_enrollment_allowlisted(rel_path)
    {
        let mut res =
            Redirect::to(&state.urls.url_for("/settings/account/2fa-setup")).into_response();
        res.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        res.headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Cookie"));
        if let Some(ref cookie_val) = refreshed_cookie
            && let Ok(hv) = HeaderValue::from_str(cookie_val)
        {
            res.headers_mut().append(header::SET_COOKIE, hv);
        }
        return res;
    }

    // 2. Layer 1 `PrivateForumGuard` when `allow_guest_access = false`
    let allow_guests = state.allow_guest_access.load(Ordering::Relaxed);
    if !allow_guests
        && auth_session.is_none()
        && !dev_switch_allowed
        && !is_private_guest_allowlisted(rel_path)
    {
        if is_trackable_nav {
            let vkey = build_guest_visitor_key(&state.form_hmac_key, client_ip, &user_agent);
            let spider = detect_spider_name(&user_agent);
            if state.should_record_presence(&vkey, "login") {
                let _ = PresenceRepo::record_guest_presence(
                    &state.pool,
                    &vkey,
                    spider,
                    "login",
                    None,
                    None,
                )
                .await;
            }
        }
        let login_url = state.urls.url_for("/login");
        let is_htmx = req.headers().contains_key("hx-request");
        let is_nav = matches!(*req.method(), Method::GET | Method::HEAD);

        let mut res = if is_nav && !is_htmx {
            let full_rel = match req.uri().query() {
                Some(q) if !q.is_empty() => format!("{raw_uri_path}?{q}"),
                _ => raw_uri_path.clone(),
            };
            let target = if state.urls.is_safe_next_url(&full_rel) {
                format!("{login_url}?next={}", pct_encode_query(&full_rel))
            } else {
                login_url
            };
            (StatusCode::FOUND, [(header::LOCATION, target)]).into_response()
        } else {
            let mut r = (StatusCode::UNAUTHORIZED, "Authentication required").into_response();
            if is_htmx && let Ok(hv) = HeaderValue::from_str(&login_url) {
                r.headers_mut().insert("hx-redirect", hv);
            }
            r
        };

        res.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        res.headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Cookie"));
        if cleared_invalid_cookie
            && let Ok(hv) = HeaderValue::from_str(&build_clear_cookie(&state.urls, cookie_name))
        {
            res.headers_mut().append(header::SET_COOKIE, hv);
        }
        return res;
    }

    // Record throttled live online presence for page views (never for static assets/APIs/health).
    if is_trackable_nav {
        let (action, board_id, topic_id) = classify_presence_route(rel_path);
        if let Some(ref sess) = auth_session {
            let vkey = format!("u:{}", sess.user.id);
            let sig = format!(
                "{action}:{}:{}:{}",
                board_id.map_or(0, |b| b.0),
                topic_id.map_or(0, |t| t.0),
                sess.user.hide_online
            );
            if state.should_record_presence(&vkey, &sig) {
                let _ = PresenceRepo::record_member_presence(
                    &state.pool,
                    sess.user.user_id(),
                    sess.user.hide_online,
                    action,
                    board_id,
                    topic_id,
                )
                .await;
            }
        } else {
            let vkey = build_guest_visitor_key(&state.form_hmac_key, client_ip, &user_agent);
            let spider = detect_spider_name(&user_agent);
            let sig = format!(
                "{action}:{}:{}",
                board_id.map_or(0, |b| b.0),
                topic_id.map_or(0, |t| t.0),
            );
            if state.should_record_presence(&vkey, &sig) {
                let _ = PresenceRepo::record_guest_presence(
                    &state.pool,
                    &vkey,
                    spider,
                    action,
                    board_id,
                    topic_id,
                )
                .await;
            }
        }
    }

    let is_authenticated = auth_session.is_some();
    req.extensions_mut().insert(AuthContext {
        session: auth_session,
    });

    let mut res = next.run(req).await;

    if let Some(ref cookie_val) = refreshed_cookie
        && !response_sets_cookie(res.headers(), cookie_name)
        && let Ok(hv) = HeaderValue::from_str(cookie_val)
    {
        res.headers_mut().append(header::SET_COOKIE, hv);
    }

    if cleared_invalid_cookie
        && !response_sets_cookie(res.headers(), cookie_name)
        && let Ok(hv) = HeaderValue::from_str(&build_clear_cookie(&state.urls, cookie_name))
    {
        res.headers_mut().append(header::SET_COOKIE, hv);
    }

    let sets_any_cookie = res.headers().contains_key(header::SET_COOKIE);
    if sets_any_cookie || (is_authenticated && !res.headers().contains_key(header::CACHE_CONTROL)) {
        res.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        res.headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Cookie"));
    }

    res
}

/// Dual CSRF verification (Spec #2 Section 4.2):
/// 1. `Origin` (or `Referer` if `Origin` absent) must match `site.public_url`'s origin.
/// 2. Submitted `_csrf` form value OR `X-CSRF-Token` header must match session `csrf_secret` in constant time.
pub fn verify_csrf(
    state: &AppState,
    headers: &HeaderMap,
    session: &AuthenticatedSession,
    form_csrf: Option<&str>,
) -> Result<(), WebError> {
    let expected_origin = Url::parse(&state.urls.public_url)
        .map_err(|_| WebError::Internal("invalid public_url".to_string()))?
        .origin()
        .ascii_serialization();

    let origin_header = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let referer_header = headers
        .get(header::REFERER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let url_source = match origin_header {
        Some(raw) if !raw.eq_ignore_ascii_case("null") => Some(raw),
        _ => referer_header,
    };

    if let Some(raw_src) = url_source {
        let Ok(parsed_src) = Url::parse(raw_src) else {
            return Err(WebError::Forbidden(
                "Invalid request origin; please reload and try again.".to_string(),
            ));
        };
        if parsed_src.origin().ascii_serialization() != expected_origin {
            return Err(WebError::Forbidden(
                "Cross-origin request rejected.".to_string(),
            ));
        }
    } else {
        let same_origin_fetch = headers
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("same-origin"));
        if !same_origin_fetch {
            return Err(WebError::Forbidden(
                if origin_header.is_some() {
                    "Invalid request origin; please reload and try again."
                } else {
                    "Session or form token missing origin header; please reload and try again."
                }
                .to_string(),
            ));
        }
    }

    let submitted = form_csrf
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            headers
                .get("x-csrf-token")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });

    let Some(token) = submitted else {
        return Err(WebError::Forbidden(
            "Session or form token missing; please reload and try again.".to_string(),
        ));
    };

    if token.len() != session.csrf_token.len()
        || !bool::from(token.as_bytes().ct_eq(session.csrf_token.as_bytes()))
    {
        return Err(WebError::Forbidden(
            "Session or form token expired; please reload and try again.".to_string(),
        ));
    }

    Ok(())
}

fn strip_base_path<'a>(uri_path: &'a str, base_path: &str) -> &'a str {
    if base_path.is_empty() {
        return uri_path;
    }
    if let Some(rest) = uri_path.strip_prefix(base_path) {
        if rest.is_empty() { "/" } else { rest }
    } else {
        uri_path
    }
}

fn is_2fa_enrollment_allowlisted(rel: &str) -> bool {
    rel == "/settings/account/2fa-setup"
        || rel == "/logout"
        || rel == "/healthz"
        || rel == "/readyz"
        || rel.starts_with("/assets/")
        || (rel.starts_with("/themes/") && rel.contains("/assets/"))
}

fn is_maintenance_allowlisted(rel: &str) -> bool {
    rel == "/login"
        || rel == "/logout"
        || rel == "/2fa"
        || rel == "/auth/passkeys/login/start"
        || rel == "/auth/passkeys/login/finish"
        || rel.starts_with("/auth/oidc/")
        || rel == "/healthz"
        || rel == "/readyz"
        || rel == "/robots.txt"
        || rel == "/favicon.ico"
        || rel.starts_with("/assets/")
        || (rel.starts_with("/themes/") && rel.contains("/assets/"))
}

fn escape_html_inline(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn is_private_guest_allowlisted(rel: &str) -> bool {
    rel == "/login"
        || rel == "/2fa"
        || rel == "/auth/passkeys/login/start"
        || rel == "/auth/passkeys/login/finish"
        || rel.starts_with("/auth/oidc/")
        || rel == "/register"
        || rel == "/verify-email"
        || rel == "/password-reset"
        || rel == "/password-reset/confirm"
        || rel == "/healthz"
        || rel == "/readyz"
        || rel == "/robots.txt"
        || rel == "/sitemap.xml"
        || is_feed_path(rel)
        || rel.starts_with("/assets/")
        || (rel.starts_with("/themes/") && rel.contains("/assets/"))
}

fn is_feed_path(rel: &str) -> bool {
    rel == "/feed"
        || (rel.starts_with("/boards/") && rel.ends_with("/feed"))
        || (rel.starts_with("/topics/") && rel.ends_with("/feed"))
}

fn pct_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}

fn is_presence_trackable_path(rel: &str) -> bool {
    !(rel.starts_with("/assets/")
        || rel.starts_with("/themes/")
        || rel.starts_with("/attachments/")
        || rel.starts_with("/avatars/")
        || rel.starts_with("/smileys/")
        || rel.starts_with("/events/")
        || rel.starts_with("/api/")
        || rel.starts_with("/.well-known/")
        || rel.starts_with("/federation/")
        || rel.ends_with(".csv")
        || rel == "/healthz"
        || rel == "/readyz"
        || rel == "/metrics"
        || rel == "/favicon.ico"
        || rel == "/robots.txt"
        || is_feed_path(rel))
}

fn build_guest_visitor_key(key: &[u8; 32], ip: std::net::IpAddr, user_agent: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(key);
    hasher.update(b"|guest|");
    hasher.update(ip.to_string().as_bytes());
    hasher.update(b"|");
    hasher.update(user_agent.as_bytes());
    let digest = hasher.finalize();
    format!("g:{}", URL_SAFE_NO_PAD.encode(&digest[..18]))
}

fn classify_presence_route(rel: &str) -> (&'static str, Option<BoardId>, Option<TopicId>) {
    if rel == "/" || rel.is_empty() {
        return ("index", None, None);
    }
    if rel == "/who" {
        return ("who", None, None);
    }
    if rel.starts_with("/plugins/activity") {
        return ("activity", None, None);
    }
    if rel == "/recent" {
        return ("recent", None, None);
    }
    if rel.starts_with("/unread") {
        return ("unread", None, None);
    }
    if rel.starts_with("/search") {
        return ("search", None, None);
    }
    if rel == "/members" {
        return ("members", None, None);
    }
    if rel.starts_with("/users/") {
        return ("profile", None, None);
    }
    if rel.starts_with("/messages") {
        return ("messages", None, None);
    }
    if rel == "/login" || rel == "/2fa" {
        return ("login", None, None);
    }
    if let Some(rest) = rel.strip_prefix("/boards/")
        && let Some(seg) = rest.split('/').next()
        && let Some((id, _)) = crate::url::parse_id_and_slug(seg)
    {
        return ("board", Some(BoardId(id)), None);
    }
    if let Some(rest) = rel.strip_prefix("/topics/")
        && let Some(seg) = rest.split('/').next()
        && let Some((id, _)) = crate::url::parse_id_and_slug(seg)
    {
        return ("topic", None, Some(TopicId(id)));
    }
    ("forum", None, None)
}
