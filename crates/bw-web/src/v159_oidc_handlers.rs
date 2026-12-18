//! v1.5.9 Phase 4: Strictly Opt-In Generic OIDC / OAuth2 Login (`BP-059`).
//!
//! - Disabled by default (`feature.oidc_login = false`).
//! - Uses PKCE (`S256`) + encrypted/authenticated `HttpOnly; SameSite=Lax` state/nonce cookie.
//! - Encrypts provider `client_secret` at rest via `state.webhook_keyring` (`SecretKeyring`).
//! - Never auto-merges unlinked accounts by email; honors `registration_mode` and `allowed_login_cidrs`.
//! - Local password + Passkey/WebAuthn remain primary; unlinking sole OIDC identity is blocked if
//!   user has neither a local password nor an enrolled passkey.

use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use base64::Engine as _;
use bw_core::ssrf::is_publicly_routable_ip;
use bw_core::types::{AccountStatus, PasswordScheme, REGISTERED_GROUP_ID, UserId};
use bw_db::moderation::AuditRepo;
use bw_db::settings::{RegistrationMode, SettingsRepo};
use bw_db::users::{NewUserInput, UserRepo};
use bw_db::v15::IpAllowlistRepo;
use bw_db::v159_oidc::OidcRepo;
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use sqlx::types::ipnetwork::IpNetwork;
use subtle::ConstantTimeEq as _;

use crate::auth_handlers::{MintSessionOptions, mint_session};
use crate::auth_middleware::{AuthContext, sanitize_user_agent, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::error::WebError;
use crate::forum_handlers::{SiteChrome, load_viewer_context, resolve_page_theme};
use crate::security_headers::CspNonce;
use crate::state::AppState;

const OIDC_TX_COOKIE: &str = "bw_oidc_tx";
const OIDC_TX_AAD: &[u8] = b"bw:oidc:tx:v1";

#[derive(Debug, Serialize, Deserialize)]
struct OidcTxPayload {
    slug: String,
    state: String,
    nonce: String,
    code_verifier: String,
    link_user_id: Option<i64>,
    exp_unix: i64,
}

#[derive(Debug, Deserialize)]
pub struct OidcStartQuery {
    pub mode: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct OidcCallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
}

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

fn rand_b64url_32() -> String {
    let mut buf = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}

fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let prefix = format!("{name}=");
    for val in headers.get_all(header::COOKIE) {
        if let Ok(raw) = val.to_str() {
            for part in raw.split(';') {
                let trimmed = part.trim();
                if let Some(v) = trimmed.strip_prefix(&prefix) {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

async fn validate_oidc_endpoint(state: &AppState, raw_url: &str) -> Result<url::Url, WebError> {
    let parsed = url::Url::parse(raw_url.trim())
        .map_err(|_| WebError::BadRequest("Invalid OIDC endpoint URL.".to_string()))?;
    let allow_loopback = state.allow_loopback_oidc_for_tests.load(Ordering::Relaxed);
    if !allow_loopback && parsed.scheme() != "https" {
        return Err(WebError::BadRequest(
            "OIDC endpoints must use https://.".to_string(),
        ));
    }
    if allow_loopback && !matches!(parsed.scheme(), "https" | "http") {
        return Err(WebError::BadRequest(
            "OIDC endpoints must use http:// or https://.".to_string(),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| WebError::BadRequest("OIDC endpoint missing host.".to_string()))?;
    let port = parsed.port_or_known_default().unwrap_or(443);
    if !allow_loopback {
        if let Ok(ip) = host
            .trim_matches(|c| c == '[' || c == ']')
            .parse::<std::net::IpAddr>()
            && !is_publicly_routable_ip(ip)
        {
            return Err(WebError::Forbidden(
                "OIDC endpoint blocked by SSRF policy.".to_string(),
            ));
        }
        let resolved = tokio::net::lookup_host((host, port))
            .await
            .map_err(|e| WebError::BadRequest(format!("OIDC host lookup failed: {e}")))?;
        let mut any = false;
        for addr in resolved {
            any = true;
            if !is_publicly_routable_ip(addr.ip()) {
                return Err(WebError::Forbidden(
                    "OIDC endpoint blocked by SSRF policy.".to_string(),
                ));
            }
        }
        if !any {
            return Err(WebError::BadRequest(
                "OIDC endpoint resolved no addresses.".to_string(),
            ));
        }
    }
    Ok(parsed)
}

fn secret_aad(slug: &str) -> Vec<u8> {
    format!("bw:oidc:secret:{slug}").into_bytes()
}

pub async fn oidc_start_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(slug): Path<String>,
    Query(q): Query<OidcStartQuery>,
) -> Result<Response, WebError> {
    let settings = SettingsRepo::load_all(&state.pool).await?;
    if !settings.feature_oidc_login {
        return Err(WebError::NotFound("OIDC login is disabled".to_string()));
    }
    let Some(provider) = OidcRepo::get_by_slug(&state.pool, &slug)
        .await?
        .filter(|p| p.enabled)
    else {
        return Err(WebError::NotFound("OIDC provider not found".to_string()));
    };

    let is_link_mode = q.mode.as_deref() == Some("link");
    let link_user_id = if is_link_mode {
        let Some(ref sess) = auth.session else {
            return Err(WebError::Unauthorized(
                "Sign in before linking an OIDC account.".to_string(),
            ));
        };
        Some(sess.user.id)
    } else {
        None
    };

    let state_tok = rand_b64url_32();
    let nonce_tok = rand_b64url_32();
    let code_verifier = rand_b64url_32();
    let challenge = pkce_s256_challenge(&code_verifier);
    let payload = OidcTxPayload {
        slug: provider.slug.clone(),
        state: state_tok.clone(),
        nonce: nonce_tok.clone(),
        code_verifier,
        link_user_id,
        exp_unix: chrono::Utc::now().timestamp() + 600,
    };
    let json_bytes = serde_json::to_vec(&payload).map_err(|e| WebError::Internal(e.to_string()))?;
    let encrypted = state
        .webhook_keyring
        .encrypt(OIDC_TX_AAD, &json_bytes)
        .map_err(|e| WebError::Internal(e.to_string()))?;
    let cookie_val = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(encrypted);

    let redirect_uri = format!(
        "{}{}",
        state.urls.public_url.trim_end_matches('/'),
        state
            .urls
            .url_for(&format!("/auth/oidc/{}/callback", provider.slug))
    );
    let mut auth_url = url::Url::parse(&provider.authorization_endpoint)
        .map_err(|_| WebError::Internal("Invalid provider authorization_endpoint".to_string()))?;
    auth_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &provider.client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", &provider.scopes)
        .append_pair("state", &state_tok)
        .append_pair("nonce", &nonce_tok)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");

    let secure_attr = if state.urls.public_url.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    let set_cookie = format!(
        "{OIDC_TX_COOKIE}={cookie_val}; Path=/; HttpOnly; SameSite=Lax; Max-Age=600{secure_attr}"
    );
    let mut resp = Redirect::to(auth_url.as_str()).into_response();
    if let Ok(hv) = HeaderValue::from_str(&set_cookie) {
        resp.headers_mut().append(header::SET_COOKIE, hv);
    }
    Ok(resp)
}

pub async fn oidc_callback_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<OidcCallbackQuery>,
) -> Result<Response, WebError> {
    let settings = SettingsRepo::load_all(&state.pool).await?;
    if !settings.feature_oidc_login {
        return Err(WebError::NotFound("OIDC login is disabled".to_string()));
    }
    if let Some(err) = q.error.as_deref().filter(|s| !s.is_empty()) {
        return Err(WebError::BadRequest(format!(
            "OIDC provider returned error: {err}"
        )));
    }
    let Some(code) = q.code.as_deref().filter(|s| !s.is_empty()) else {
        return Err(WebError::BadRequest(
            "Missing OIDC authorization code.".to_string(),
        ));
    };
    let Some(supplied_state) = q.state.as_deref().filter(|s| !s.is_empty()) else {
        return Err(WebError::BadRequest(
            "Missing OIDC state parameter.".to_string(),
        ));
    };
    let Some(raw_cookie) = extract_cookie(&headers, OIDC_TX_COOKIE) else {
        return Err(WebError::Forbidden(
            "Missing OIDC transaction state cookie.".to_string(),
        ));
    };
    let cipher = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw_cookie.as_bytes())
        .map_err(|_| WebError::Forbidden("Invalid OIDC state cookie.".to_string()))?;
    let plain = state
        .webhook_keyring
        .decrypt(OIDC_TX_AAD, &cipher)
        .map_err(|_| WebError::Forbidden("OIDC state cookie verification failed.".to_string()))?;
    let tx: OidcTxPayload = serde_json::from_slice(&plain)
        .map_err(|_| WebError::Forbidden("Malformed OIDC state cookie.".to_string()))?;

    if tx.exp_unix < chrono::Utc::now().timestamp()
        || !tx.slug.eq_ignore_ascii_case(&slug)
        || !bool::from(tx.state.as_bytes().ct_eq(supplied_state.as_bytes()))
    {
        return Err(WebError::Forbidden(
            "OIDC state verification failed or expired.".to_string(),
        ));
    }

    let Some(provider) = OidcRepo::get_by_slug(&state.pool, &slug)
        .await?
        .filter(|p| p.enabled)
    else {
        return Err(WebError::NotFound("OIDC provider not found".to_string()));
    };

    let token_url = validate_oidc_endpoint(&state, &provider.token_endpoint).await?;
    let userinfo_url = validate_oidc_endpoint(&state, &provider.userinfo_endpoint).await?;

    let secret_bytes = base64::engine::general_purpose::STANDARD
        .decode(provider.client_secret_encrypted.as_bytes())
        .map_err(|_| WebError::Internal("Corrupt encrypted OIDC client secret".to_string()))?;
    let plain_secret = state
        .webhook_keyring
        .decrypt(&secret_aad(&provider.slug), &secret_bytes)
        .map_err(|_| WebError::Internal("Failed to decrypt OIDC client secret".to_string()))?;
    let client_secret = String::from_utf8_lossy(&plain_secret).into_owned();

    let redirect_uri = format!(
        "{}{}",
        state.urls.public_url.trim_end_matches('/'),
        state
            .urls
            .url_for(&format!("/auth/oidc/{}/callback", provider.slug))
    );

    let http_client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .user_agent("Boardwright-OIDC/1.0")
        .build()
        .map_err(|e| WebError::Internal(e.to_string()))?;

    let token_form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "authorization_code")
        .append_pair("code", code)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("client_id", &provider.client_id)
        .append_pair("client_secret", &client_secret)
        .append_pair("code_verifier", &tx.code_verifier)
        .finish();
    let token_resp = http_client
        .post(token_url)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .header(reqwest::header::ACCEPT, "application/json")
        .body(token_form)
        .send()
        .await
        .map_err(|e| WebError::BadRequest(format!("OIDC token exchange failed: {e}")))?;
    if !token_resp.status().is_success() {
        return Err(WebError::Forbidden(format!(
            "OIDC token endpoint rejected request (HTTP {}).",
            token_resp.status()
        )));
    }
    let token_bytes = token_resp
        .bytes()
        .await
        .map_err(|e| WebError::BadRequest(format!("Invalid OIDC token response: {e}")))?;
    let token_json: serde_json::Value = serde_json::from_slice(&token_bytes)
        .map_err(|e| WebError::BadRequest(format!("Invalid OIDC token JSON: {e}")))?;
    let Some(access_token) = token_json.get("access_token").and_then(|v| v.as_str()) else {
        return Err(WebError::Forbidden(
            "OIDC token response missing access_token.".to_string(),
        ));
    };

    let ui_resp = http_client
        .get(userinfo_url)
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {access_token}"),
        )
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| WebError::BadRequest(format!("OIDC userinfo request failed: {e}")))?;
    if !ui_resp.status().is_success() {
        return Err(WebError::Forbidden(format!(
            "OIDC userinfo endpoint failed (HTTP {}).",
            ui_resp.status()
        )));
    }
    let ui_bytes = ui_resp
        .bytes()
        .await
        .map_err(|e| WebError::BadRequest(format!("Invalid OIDC userinfo response: {e}")))?;
    let ui_json: serde_json::Value = serde_json::from_slice(&ui_bytes)
        .map_err(|e| WebError::BadRequest(format!("Invalid OIDC userinfo JSON: {e}")))?;
    let Some(subject) = ui_json
        .get("sub")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(WebError::Forbidden(
            "OIDC userinfo missing required 'sub' claim.".to_string(),
        ));
    };
    let email = ui_json
        .get("email")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let preferred_username = ui_json
        .get("preferred_username")
        .or_else(|| ui_json.get("nickname"))
        .or_else(|| ui_json.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("oidc_user")
        .trim()
        .to_string();

    let clear_tx_cookie = format!("{OIDC_TX_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0");

    // 1. Account Linking Flow (explicitly initiated from /settings/account)
    if let Some(link_uid) = tx.link_user_id {
        let Some(ref sess) = auth.session else {
            return Err(WebError::Unauthorized(
                "Session required to finish linking OIDC account.".to_string(),
            ));
        };
        if sess.user.id != link_uid {
            return Err(WebError::Forbidden("OIDC link user mismatch.".to_string()));
        }
        if let Some(existing_owner) =
            OidcRepo::find_user_id_by_identity(&state.pool, provider.id, subject).await?
            && existing_owner.0 != link_uid
        {
            return Err(WebError::Forbidden(
                "This external identity is already linked to another account.".to_string(),
            ));
        }
        OidcRepo::link_identity(&state.pool, UserId(link_uid), provider.id, subject, &email)
            .await?;
        let mut resp = Redirect::to(&state.urls.url_for("/settings/account")).into_response();
        if let Ok(hv) = HeaderValue::from_str(&clear_tx_cookie) {
            resp.headers_mut().append(header::SET_COOKIE, hv);
        }
        return Ok(resp);
    }

    // 2. Existing Linked Account Sign-In
    if let Some(uid) = OidcRepo::find_user_id_by_identity(&state.pool, provider.id, subject).await?
    {
        let Some(user) = UserRepo::find_by_id(&state.pool, uid).await? else {
            return Err(WebError::Forbidden("Account no longer exists.".to_string()));
        };
        if user.status != "active" {
            return Err(WebError::Forbidden(
                "This account is not active.".to_string(),
            ));
        }
        // Honor per-user IP allowlist (`allowed_login_cidrs`) on OIDC login too!
        let allowed_cidrs = IpAllowlistRepo::get_allowed_cidrs(&state.pool, uid).await?;
        if !bw_core::ip_allowlist::ip_matches_allowlist(client_ip, &allowed_cidrs) {
            return Err(WebError::Forbidden(
                "Sign-in from this IP address is blocked by your account IP allowlist.".to_string(),
            ));
        }
        let user_agent = sanitize_user_agent(&headers);
        let minted = mint_session(
            &state,
            MintSessionOptions {
                user_id: uid,
                is_2fa_enrollment_only: false,
                remember_me: false,
                client_ip,
                user_agent: &user_agent,
            },
        )
        .await?;
        let mut resp = Redirect::to(&state.urls.url_for("/")).into_response();
        if let Ok(hv) = HeaderValue::from_str(&minted.cookie_header) {
            resp.headers_mut().append(header::SET_COOKIE, hv);
        }
        if let Ok(hv) = HeaderValue::from_str(&clear_tx_cookie) {
            resp.headers_mut().append(header::SET_COOKIE, hv);
        }
        return Ok(resp);
    }

    // 3. New Account Provisioning — NEVER auto-merge by email; strictly honor registration_mode!
    if !provider.allow_registration
        || matches!(
            settings.registration_mode,
            RegistrationMode::Closed | RegistrationMode::InviteOnly
        )
    {
        return Err(WebError::Forbidden(
            "Self-registration via OIDC is disabled by site policy. Sign in with your local account and link OIDC in Account Settings.".to_string(),
        ));
    }

    if !email.is_empty()
        && bw_db::v159_admin::is_email_domain_blocked(&email, &settings.blocked_email_domains)
    {
        return Err(WebError::Forbidden(
            "Registration from this email domain is not permitted.".to_string(),
        ));
    }

    let base_uname: String = preferred_username
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(24)
        .collect::<String>()
        .to_ascii_lowercase();
    let mut candidate = if base_uname.len() >= 3 {
        base_uname
    } else {
        format!("oidc_{}", &rand_b64url_32()[..8])
    };
    if UserRepo::find_by_username_ci(&state.pool, &candidate)
        .await?
        .is_some()
    {
        candidate = format!(
            "{}_{}",
            candidate,
            rand_b64url_32()[..6].to_ascii_lowercase()
        );
    }
    let email_exists: bool = if email.contains('@') {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE LOWER(email) = LOWER($1))")
            .bind(&email)
            .fetch_one(&state.pool)
            .await
            .map_err(bw_db::error::DbError::from)?
    } else {
        true
    };
    let final_email = if email.contains('@') && !email_exists {
        email.clone()
    } else {
        format!("{candidate}@oidc.invalid")
    };
    let status = if settings.registration_mode == RegistrationMode::Approval {
        AccountStatus::PendingApproval
    } else {
        AccountStatus::Active
    };

    let created = UserRepo::create_user(
        &state.pool,
        NewUserInput {
            username: candidate.clone(),
            display_name: preferred_username.chars().take(48).collect(),
            email: final_email,
            password_hash: "!".to_string(),
            password_scheme: PasswordScheme::Disabled,
            status,
            primary_group_id: REGISTERED_GROUP_ID,
            default_post_format: settings.default_post_format,
            unread_lookback_days: 0,
        },
    )
    .await?;
    OidcRepo::link_identity(&state.pool, created.user_id(), provider.id, subject, &email).await?;

    if status == AccountStatus::PendingApproval {
        let mut resp = (
            StatusCode::ACCEPTED,
            "Your OIDC account has been created and is awaiting administrator approval.",
        )
            .into_response();
        if let Ok(hv) = HeaderValue::from_str(&clear_tx_cookie) {
            resp.headers_mut().append(header::SET_COOKIE, hv);
        }
        return Ok(resp);
    }

    let user_agent = sanitize_user_agent(&headers);
    let minted = mint_session(
        &state,
        MintSessionOptions {
            user_id: created.user_id(),
            is_2fa_enrollment_only: false,
            remember_me: false,
            client_ip,
            user_agent: &user_agent,
        },
    )
    .await?;
    let mut resp = Redirect::to(&state.urls.url_for("/")).into_response();
    if let Ok(hv) = HeaderValue::from_str(&minted.cookie_header) {
        resp.headers_mut().append(header::SET_COOKIE, hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&clear_tx_cookie) {
        resp.headers_mut().append(header::SET_COOKIE, hv);
    }
    Ok(resp)
}

#[derive(Debug, Deserialize)]
pub struct CsrfOnlyForm {
    pub _csrf: Option<String>,
}

pub async fn account_oidc_unlink_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(identity_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let uid = sess.user.user_id();
    let identities = OidcRepo::list_user_identities(&state.pool, uid).await?;
    let passkey_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM user_passkeys WHERE user_id = $1")
            .bind(uid.0)
            .fetch_one(&state.pool)
            .await
            .map_err(bw_db::error::DbError::from)?;
    let has_local_password = sess.user.scheme() != PasswordScheme::Disabled;
    if !has_local_password && passkey_count == 0 && identities.len() <= 1 {
        return Err(WebError::BadRequest(
            "Cannot unlink your sole OIDC login without setting a password or enrolling a passkey first.".to_string(),
        ));
    }
    OidcRepo::unlink_identity(&state.pool, uid, identity_id).await?;
    Ok(Redirect::to(&state.urls.url_for("/settings/account")).into_response())
}

// ---------------------------------------------------------------------------
// Admin OIDC Management (`/admin/oidc`)
// ---------------------------------------------------------------------------

pub async fn admin_oidc_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    let ctx = load_viewer_context(&state, &auth).await?;
    let providers = OidcRepo::list_all_providers(&state.pool).await?;
    let providers_vm: Vec<serde_json::Value> = providers
        .into_iter()
        .map(|p| {
            let callback_url = format!(
                "{}{}",
                state.urls.public_url.trim_end_matches('/'),
                state
                    .urls
                    .url_for(&format!("/auth/oidc/{}/callback", p.slug))
            );
            serde_json::json!({
                "id": p.id,
                "slug": p.slug,
                "display_name": p.display_name,
                "issuer_url": p.issuer_url,
                "authorization_endpoint": p.authorization_endpoint,
                "token_endpoint": p.token_endpoint,
                "userinfo_endpoint": p.userinfo_endpoint,
                "client_id": p.client_id,
                "scopes": p.scopes,
                "enabled": p.enabled,
                "allow_registration": p.allow_registration,
                "callback_url": callback_url,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/admin_oidc.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "OIDC / OAuth2 Login".to_string() },
            "theme": theme,
            "page_title": "Admin — OIDC Login",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_staff": true,
            "viewer_is_admin": true,
            "unread_badge": ctx.unread_badge,
            "feature_oidc_login": ctx.settings.feature_oidc_login,
            "providers": providers_vm,
        }),
    )?;
    Ok(Html(html).into_response())
}

#[derive(Debug, Deserialize)]
pub struct AdminOidcToggleGlobalForm {
    pub _csrf: Option<String>,
    pub feature_oidc_login: Option<String>,
}

pub async fn admin_oidc_toggle_global_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<AdminOidcToggleGlobalForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let enabled = form.feature_oidc_login.is_some();
    SettingsRepo::set_raw(
        &state.pool,
        "feature.oidc_login",
        serde_json::Value::Bool(enabled),
        Some(sess.user.user_id()),
    )
    .await?;
    state.invalidate_metadata_cache();
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.oidc_global_toggle",
        "settings",
        None,
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "enabled": enabled }),
    )
    .await;
    Ok(Redirect::to(&state.urls.url_for("/admin/oidc")).into_response())
}

#[derive(Debug, Deserialize)]
pub struct AdminOidcCreateForm {
    pub _csrf: Option<String>,
    pub slug: String,
    pub display_name: String,
    pub issuer_url: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: String,
    pub client_id: String,
    pub client_secret: String,
    pub scopes: Option<String>,
    pub allow_registration: Option<String>,
}

pub async fn admin_oidc_create_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<AdminOidcCreateForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let clean_slug = bw_db::v159_pages::validate_page_slug(&form.slug)?;
    if form.client_secret.trim().is_empty() {
        return Err(WebError::BadRequest(
            "OIDC client_secret is required.".to_string(),
        ));
    }
    let enc = state
        .webhook_keyring
        .encrypt(
            &secret_aad(&clean_slug),
            form.client_secret.trim().as_bytes(),
        )
        .map_err(|e| WebError::Internal(e.to_string()))?;
    let enc_b64 = base64::engine::general_purpose::STANDARD.encode(enc);
    let rec = OidcRepo::create_provider(
        &state.pool,
        &clean_slug,
        &form.display_name,
        &form.issuer_url,
        &form.authorization_endpoint,
        &form.token_endpoint,
        &form.userinfo_endpoint,
        &form.client_id,
        &enc_b64,
        form.scopes.as_deref().unwrap_or("openid profile email"),
        true,
        form.allow_registration.is_some(),
    )
    .await?;
    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.oidc_provider_created",
        "oidc_provider",
        Some(rec.id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "slug": rec.slug }),
    )
    .await;
    Ok(Redirect::to(&state.urls.url_for("/admin/oidc")).into_response())
}

#[derive(Debug, Deserialize)]
pub struct AdminOidcToggleProviderForm {
    pub _csrf: Option<String>,
    pub enabled: Option<String>,
    pub allow_registration: Option<String>,
}

pub async fn admin_oidc_toggle_provider_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(provider_id): Path<i64>,
    axum::Form(form): axum::Form<AdminOidcToggleProviderForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    OidcRepo::toggle_provider(
        &state.pool,
        provider_id,
        form.enabled.is_some(),
        form.allow_registration.is_some(),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/oidc")).into_response())
}

pub async fn admin_oidc_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(provider_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    OidcRepo::delete_provider(&state.pool, provider_id).await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/oidc")).into_response())
}
