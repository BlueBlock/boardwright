//! Authentication, TOTP 2FA, registration modes, email verification, and password reset handlers.

use std::sync::atomic::Ordering;
use std::time::Duration as StdDuration;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Form;
use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bw_core::password::{
    hash_password, validate_password_policy, validate_username, verify_password,
};
use bw_core::totp::{
    base32_encode, build_otpauth_uri, decrypt_totp_secret_with_keyring,
    encrypt_totp_secret_with_keyring, generate_recovery_codes, generate_totp_secret,
    hash_recovery_code_v2, recovery_code_candidate_hashes, verify_totp_code,
};
use bw_core::types::{AccountStatus, PasswordScheme, REGISTERED_GROUP_ID, UserId};
use bw_db::auth::AuthRepo;
use bw_db::settings::{RegistrationMode, SettingsRepo};
use bw_db::users::{NewUserInput, UserRecord, UserRepo};
use chrono::{Duration, Utc};
use hmac::{Hmac, Mac};
use qrcode::QrCode;
use qrcode::render::svg;
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use sqlx::types::ipnetwork::IpNetwork;
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

use crate::auth_middleware::{
    AuthContext, CookieSameSite, build_clear_cookie, build_clear_cookie_with_same_site,
    build_set_cookie, build_set_cookie_with_same_site, extract_cookie, pending_2fa_cookie_name,
    sanitize_user_agent, session_cookie_name, sha256_bytes, verify_csrf,
    verify_optional_same_origin,
};
use crate::client_ip::ResolvedClientIp;
use crate::error::WebError;
use crate::rate_limit::{
    check_db_lockout, record_2fa_account_failure, record_layer_b_and_c_failure, scope_key_2fa_acct,
    scope_key_acct, scope_key_ip_acct,
};
use crate::security_headers::CspNonce;
use crate::state::AppState;
use crate::themes::{ThemeResolutionInput, ThemeViewMeta};

#[derive(Debug, Serialize)]
struct SiteChrome {
    name: String,
    tagline: String,
}

#[derive(Debug, Serialize)]
struct OidcLoginButton {
    slug: String,
    display_name: String,
    start_url: String,
}

#[derive(Debug, Serialize)]
struct LoginCtx {
    site: SiteChrome,
    theme: ThemeViewMeta,
    page_title: String,
    csp_nonce: String,
    csrf_token: String,
    viewer_authenticated: bool,
    viewer_is_admin: bool,
    error: Option<String>,
    next_url: Option<String>,
    registration_open: bool,
    oidc_providers: Vec<OidcLoginButton>,
}

#[derive(Debug, Deserialize)]
pub struct LoginQuery {
    next: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct LoginForm {
    identifier: String,
    password: String,
    remember_me: Option<String>,
    next: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CsrfOnlyForm {
    _csrf: Option<String>,
}

#[derive(Debug, Serialize)]
struct TwoFaCtx {
    site: SiteChrome,
    theme: ThemeViewMeta,
    page_title: String,
    csp_nonce: String,
    csrf_token: String,
    viewer_authenticated: bool,
    viewer_is_admin: bool,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TwoFaForm {
    code: String,
}

#[derive(Debug, Serialize)]
struct TotpSetupCtx {
    site: SiteChrome,
    theme: ThemeViewMeta,
    page_title: String,
    csp_nonce: String,
    csrf_token: String,
    viewer_authenticated: bool,
    viewer_is_admin: bool,
    qr_svg: String,
    secret_b32: String,
    error: Option<String>,
    recovery_codes: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
pub struct TotpSetupForm {
    _csrf: Option<String>,
    code: String,
}

#[derive(Debug, Serialize)]
struct RegisterCtx {
    site: SiteChrome,
    theme: ThemeViewMeta,
    page_title: String,
    csp_nonce: String,
    csrf_token: String,
    viewer_authenticated: bool,
    viewer_is_admin: bool,
    invite_required: bool,
    issued_at_sig: String,
    qa_id: Option<i64>,
    qa_question: Option<String>,
    error: Option<String>,
    notice: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RegisterForm {
    username: String,
    display_name: Option<String>,
    email: String,
    password: String,
    invite_code: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    qa_id: Option<i64>,
    qa_answer: Option<String>,
    website_hp: Option<String>,
    issued_at_sig: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TokenQuery {
    token: Option<String>,
}

#[derive(Debug, Serialize)]
struct PasswordResetCtx {
    site: SiteChrome,
    theme: ThemeViewMeta,
    page_title: String,
    csp_nonce: String,
    csrf_token: String,
    viewer_authenticated: bool,
    viewer_is_admin: bool,
    notice: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PasswordResetReqForm {
    email: String,
}

#[derive(Debug, Deserialize)]
pub struct PasswordResetConfirmForm {
    token: String,
    new_password: String,
}

pub async fn login_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<LoginQuery>,
) -> Result<Response, WebError> {
    if auth.session.is_some() {
        return Ok(Redirect::to(&state.urls.url_for("/")).into_response());
    }
    let settings = SettingsRepo::load_all(&state.pool).await?;
    let next_url = q.next.filter(|n| state.urls.is_safe_next_url(n));
    let oidc_providers = if settings.feature_oidc_login {
        bw_db::v159_oidc::OidcRepo::list_enabled_providers(&state.pool)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|p| OidcLoginButton {
                start_url: state.urls.url_for(&format!("/auth/oidc/{}/start", p.slug)),
                slug: p.slug,
                display_name: p.display_name,
            })
            .collect()
    } else {
        Vec::new()
    };
    let html = render_login_with_oidc(
        &state,
        &settings.site_name,
        nonce.0,
        None,
        next_url,
        settings.registration_mode != RegistrationMode::Closed,
        oidc_providers,
    )?;
    Ok(Html(html).into_response())
}

pub async fn login_post(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Result<Response, WebError> {
    verify_optional_same_origin(&state, &headers)?;
    let user_agent = sanitize_user_agent(&headers);
    let settings = SettingsRepo::load_all(&state.pool).await?;
    let ident = form.identifier.trim().to_string();
    let lower_ident = ident.to_ascii_lowercase();
    let password = Zeroizing::new(form.password);
    let remember_me = form
        .remember_me
        .as_deref()
        .is_some_and(|v| !v.is_empty() && v != "0" && v != "false");
    let next_url = form
        .next
        .as_deref()
        .map(str::trim)
        .filter(|n| state.urls.is_safe_next_url(n))
        .map(ToOwned::to_owned);

    // 1. Check Layer A (per-IP), Layer B (IP+account), and Layer C (distributed spray)
    //    BEFORE acquiring the Argon2id/bcrypt semaphore.
    if let Some(retry) = state.rate_limiter.check_ip_login_limit(client_ip) {
        tracing::warn!(
            event = "auth.lockout_triggered",
            client_ip = %client_ip,
            lockout_scope = "ip",
            retry_after_seconds = retry,
            "Layer A per-IP login rate limit hit"
        );
        return Err(WebError::TooManyRequests {
            retry_after: retry,
            message: "Too many failed login attempts. Please wait and try again.".to_string(),
        });
    }
    if let Some(retry) =
        check_db_lockout(&state.pool, &scope_key_ip_acct(client_ip, &lower_ident)).await
    {
        return Err(WebError::TooManyRequests {
            retry_after: retry,
            message: "Too many failed login attempts for this account. Please wait and try again."
                .to_string(),
        });
    }
    if let Some(retry) = check_db_lockout(&state.pool, &scope_key_acct(&lower_ident)).await {
        return Err(WebError::TooManyRequests {
            retry_after: retry,
            message: "Login temporarily paused due to high failure volume. You may reset your password or retry shortly."
                .to_string(),
        });
    }

    // 2. Bounded hash verification semaphore (anti-CPU/RAM exhaustion)
    let _permit = tokio::time::timeout(StdDuration::from_secs(2), state.hash_semaphore.acquire())
        .await
        .map_err(|_| WebError::ServiceUnavailable {
            retry_after: 5,
            message: "Server busy; please retry shortly.".to_string(),
        })?
        .map_err(|_| WebError::Internal("semaphore closed".to_string()))?;

    let user_opt = UserRepo::find_by_username_or_email(&state.pool, &ident).await?;
    let dummy_hash = state.dummy_argon2_hash.clone();
    let cfg = state.argon2_config;

    let verify_outcome = match &user_opt {
        Some(user) => {
            let uname = user.username.clone();
            let stored = user.password_hash.clone();
            let scheme = user.scheme();
            let pw_clone = Zeroizing::new((*password).clone());
            tokio::task::spawn_blocking(move || {
                verify_password(&uname, &pw_clone, &stored, scheme, cfg)
            })
            .await
            .map_err(|e| WebError::Internal(e.to_string()))?
        }
        None => {
            // Timing parity dummy Argon2id check
            let pw_clone = Zeroizing::new((*password).clone());
            tokio::task::spawn_blocking(move || {
                let _ = verify_password("", &pw_clone, &dummy_hash, PasswordScheme::Argon2id, cfg);
            })
            .await
            .map_err(|e| WebError::Internal(e.to_string()))?;
            bw_core::password::VerifyOutcome {
                valid: false,
                needs_rehash: false,
            }
        }
    };

    let Some(user) = user_opt else {
        return handle_failed_login(
            &state,
            &settings.site_name,
            nonce.0,
            client_ip,
            &lower_ident,
            next_url,
            settings.registration_mode != RegistrationMode::Closed,
        )
        .await;
    };

    if !verify_outcome.valid {
        return handle_failed_login(
            &state,
            &settings.site_name,
            nonce.0,
            client_ip,
            &lower_ident,
            next_url,
            settings.registration_mode != RegistrationMode::Closed,
        )
        .await;
    }

    // Clear Layer B lockout on verified password
    let _ = UserRepo::clear_lockout(&state.pool, &scope_key_ip_acct(client_ip, &lower_ident)).await;

    // Transparent legacy SMF / weak hash upgrade to Argon2id
    if verify_outcome.needs_rehash {
        let pw_clone = Zeroizing::new((*password).clone());
        let upgraded = tokio::task::spawn_blocking(move || hash_password(&pw_clone, cfg))
            .await
            .map_err(|e| WebError::Internal(e.to_string()))?
            .map_err(|e| WebError::Internal(e.to_string()))?;
        UserRepo::upgrade_password_hash(&state.pool, user.user_id(), &upgraded).await?;
    }
    drop(password);

    // Check per-user login IP allowlist (BP-010) before granting session.
    let allowed_cidrs =
        bw_db::v15::IpAllowlistRepo::get_allowed_cidrs(&state.pool, user.user_id()).await?;
    if !bw_core::ip_allowlist::ip_matches_allowlist(client_ip, &allowed_cidrs) {
        let _ = bw_db::moderation::AuditRepo::record(
            &state.pool,
            Some(user.user_id()),
            &user.display_name,
            "auth.login.ip_blocked",
            "user",
            Some(user.id),
            Some(IpNetwork::from(client_ip)),
            serde_json::json!({ "client_ip": client_ip.to_string() }),
        )
        .await;
        return render_status_blocked(
            &state,
            &settings.site_name,
            nonce.0,
            "Sign-in from this IP address is not permitted by your account IP allowlist.",
            next_url,
            settings.registration_mode != RegistrationMode::Closed,
        );
    }

    // Check lifecycle status & active full bans ONLY after password verification succeeds
    match user.account_status() {
        AccountStatus::PendingEmail => {
            return render_status_blocked(
                &state,
                &settings.site_name,
                nonce.0,
                "Please verify your email address before signing in.",
                next_url,
                settings.registration_mode != RegistrationMode::Closed,
            );
        }
        AccountStatus::PendingApproval => {
            return render_status_blocked(
                &state,
                &settings.site_name,
                nonce.0,
                "Your account is pending moderator approval.",
                next_url,
                settings.registration_mode != RegistrationMode::Closed,
            );
        }
        AccountStatus::Deactivated => {
            return render_status_blocked(
                &state,
                &settings.site_name,
                nonce.0,
                "This account has been deactivated.",
                next_url,
                settings.registration_mode != RegistrationMode::Closed,
            );
        }
        AccountStatus::Active => {}
    }

    if let Some((reason, expires)) = AuthRepo::find_active_ban(
        &state.pool,
        Some(user.user_id()),
        Some(&user.email),
        Some(client_ip),
        &["full"],
    )
    .await?
    {
        let expiry_text = expires
            .map(|e| format!(" (until {})", e.format("%Y-%m-%d %H:%M UTC")))
            .unwrap_or_default();
        return render_status_blocked(
            &state,
            &settings.site_name,
            nonce.0,
            &format!("Account suspended{expiry_text}: {reason}"),
            next_url,
            settings.registration_mode != RegistrationMode::Closed,
        );
    }

    // Revoke any pre-existing session on this browser before issuing a new auth challenge/session.
    if let Some(ref existing) = auth.session {
        let _ = UserRepo::delete_session(&state.pool, &existing.session_id_hash).await;
    }

    // 2FA enforcement check
    if let Some(totp_rec) = AuthRepo::get_user_totp(&state.pool, user.user_id()).await?
        && totp_rec.enabled
    {
        let raw_challenge = random_token_b64();
        let challenge_hash = sha256_bytes(&raw_challenge);
        AuthRepo::create_pending_2fa(
            &state.pool,
            &challenge_hash,
            user.user_id(),
            remember_me,
            next_url.as_deref(),
            Utc::now() + Duration::minutes(5),
        )
        .await?;

        let pending_name = pending_2fa_cookie_name(&state.urls);
        let mut res = Redirect::to(&state.urls.url_for("/2fa")).into_response();
        let cookie_val = build_set_cookie_with_same_site(
            &state.urls,
            pending_name,
            &raw_challenge,
            300,
            CookieSameSite::Strict,
        );
        if let Ok(hv) = HeaderValue::from_str(&cookie_val) {
            res.headers_mut().append(header::SET_COOKIE, hv);
        }
        return Ok(res);
    }

    let require_2fa = AuthRepo::user_requires_2fa(&state.pool, user.user_id()).await?;
    if require_2fa {
        return create_session_response(
            &state,
            &user,
            true,
            remember_me,
            client_ip,
            &user_agent,
            &state.urls.url_for("/settings/account/2fa-setup"),
        )
        .await;
    }

    let target = next_url.unwrap_or_else(|| state.urls.url_for("/"));
    create_session_response(
        &state,
        &user,
        false,
        remember_me,
        client_ip,
        &user_agent,
        &target,
    )
    .await
}

pub async fn logout_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let Some(sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/")).into_response());
    };
    verify_csrf(&state, &headers, &sess, form._csrf.as_deref())?;
    UserRepo::delete_session(&state.pool, &sess.session_id_hash).await?;

    let target = if state.allow_guest_access.load(Ordering::Relaxed) {
        state.urls.url_for("/")
    } else {
        state.urls.url_for("/login")
    };
    let mut res = Redirect::to(&target).into_response();
    let cookie_name = session_cookie_name(&state.urls);
    if let Ok(hv) = HeaderValue::from_str(&build_clear_cookie(&state.urls, cookie_name)) {
        res.headers_mut().append(header::SET_COOKIE, hv);
    }
    Ok(res)
}

pub async fn two_factor_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    headers: HeaderMap,
) -> Result<Response, WebError> {
    let pending_name = pending_2fa_cookie_name(&state.urls);
    let Some(raw) = extract_cookie(&headers, pending_name) else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let hash = sha256_bytes(&raw);
    if AuthRepo::get_active_pending_2fa(&state.pool, &hash)
        .await?
        .is_none()
    {
        let mut res = Redirect::to(&state.urls.url_for("/login")).into_response();
        if let Ok(hv) = HeaderValue::from_str(&build_clear_cookie_with_same_site(
            &state.urls,
            pending_name,
            CookieSameSite::Strict,
        )) {
            res.headers_mut().append(header::SET_COOKIE, hv);
        }
        return Ok(res);
    }
    let settings = SettingsRepo::load_all(&state.pool).await?;
    let html = render_two_fa(&state, &settings.site_name, nonce.0, None)?;
    let mut res = Html(html).into_response();
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    res.headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Cookie"));
    Ok(res)
}

pub async fn two_factor_post(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<TwoFaForm>,
) -> Result<Response, WebError> {
    verify_optional_same_origin(&state, &headers)?;
    if let Some(retry) = state.rate_limiter.check_and_record_ip_2fa(client_ip) {
        return Err(WebError::TooManyRequests {
            retry_after: retry,
            message: "Too many 2FA attempts. Please wait and try again.".to_string(),
        });
    }

    let pending_name = pending_2fa_cookie_name(&state.urls);
    let Some(raw) = extract_cookie(&headers, pending_name) else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let challenge_hash = sha256_bytes(&raw);
    let Some(challenge) = AuthRepo::get_active_pending_2fa(&state.pool, &challenge_hash).await?
    else {
        let mut res = Redirect::to(&state.urls.url_for("/login")).into_response();
        if let Ok(hv) = HeaderValue::from_str(&build_clear_cookie_with_same_site(
            &state.urls,
            pending_name,
            CookieSameSite::Strict,
        )) {
            res.headers_mut().append(header::SET_COOKIE, hv);
        }
        return Ok(res);
    };

    let settings = SettingsRepo::load_all(&state.pool).await?;
    let uid = UserId(challenge.user_id);
    if let Some(retry) = check_db_lockout(&state.pool, &scope_key_2fa_acct(uid.0)).await {
        return Err(WebError::TooManyRequests {
            retry_after: retry,
            message: "Too many failed 2FA attempts for this account. Please wait and try again."
                .to_string(),
        });
    }

    let Some(totp_rec) = AuthRepo::get_user_totp(&state.pool, uid)
        .await?
        .filter(|rec| rec.enabled)
    else {
        AuthRepo::delete_pending_2fa(&state.pool, &challenge_hash).await?;
        let mut res = Redirect::to(&state.urls.url_for("/login")).into_response();
        if let Ok(hv) = HeaderValue::from_str(&build_clear_cookie_with_same_site(
            &state.urls,
            pending_name,
            CookieSameSite::Strict,
        )) {
            res.headers_mut().append(header::SET_COOKIE, hv);
        }
        return Ok(res);
    };
    let (secret, needs_reencrypt) =
        decrypt_totp_secret_with_keyring(&state.totp_keyring, uid, &totp_rec.secret_encrypted)
            .map_err(|e| WebError::Internal(e.to_string()))?;
    if needs_reencrypt
        && let Ok(upgraded) = encrypt_totp_secret_with_keyring(&state.totp_keyring, uid, &secret)
    {
        let _ = sqlx::query("UPDATE user_totp SET secret_encrypted = $2 WHERE user_id = $1")
            .bind(uid.0)
            .bind(upgraded)
            .execute(&state.pool)
            .await;
    }

    let submitted = form.code.trim();
    let now_secs = unix_now_secs();
    let mut verified = false;

    if let Some(matched_step) =
        verify_totp_code(&secret, submitted, now_secs, totp_rec.last_used_time_step)
    {
        verified = AuthRepo::advance_totp_time_step(&state.pool, uid, matched_step).await?;
    } else {
        let candidates = recovery_code_candidate_hashes(&state.totp_keyring, uid, submitted);
        if !candidates.is_empty()
            && AuthRepo::consume_recovery_code_any(&state.pool, uid, &candidates).await?
        {
            verified = true;
        }
    }

    if !verified {
        let _ = record_2fa_account_failure(&state.pool, uid.0).await;
        let attempts =
            AuthRepo::increment_pending_2fa_attempts(&state.pool, &challenge_hash).await?;
        tracing::warn!(
            event = "auth.login_failed",
            client_ip = %client_ip,
            reason = "invalid_2fa",
            attempts = attempts,
            "2FA verification failed"
        );
        if attempts >= 5 {
            AuthRepo::delete_pending_2fa(&state.pool, &challenge_hash).await?;
            let mut res = (
                StatusCode::UNAUTHORIZED,
                "Too many invalid 2FA codes; please sign in again.",
            )
                .into_response();
            if let Ok(hv) = HeaderValue::from_str(&build_clear_cookie_with_same_site(
                &state.urls,
                pending_name,
                CookieSameSite::Strict,
            )) {
                res.headers_mut().append(header::SET_COOKIE, hv);
            }
            return Ok(res);
        }
        let html = render_two_fa(
            &state,
            &settings.site_name,
            nonce.0,
            Some("Invalid authenticator or recovery code.".to_string()),
        )?;
        let mut res = (StatusCode::UNAUTHORIZED, Html(html)).into_response();
        res.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        res.headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Cookie"));
        return Ok(res);
    }

    let _ = UserRepo::clear_lockout(&state.pool, &scope_key_2fa_acct(uid.0)).await;
    AuthRepo::delete_pending_2fa(&state.pool, &challenge_hash).await?;
    let Some(user) = UserRepo::find_by_id(&state.pool, uid).await? else {
        return Err(WebError::Unauthorized("Account unavailable".to_string()));
    };

    let clear_pending_hv = HeaderValue::from_str(&build_clear_cookie_with_same_site(
        &state.urls,
        pending_name,
        CookieSameSite::Strict,
    ))
    .ok();

    if user.account_status() != AccountStatus::Active
        || AuthRepo::find_active_ban(
            &state.pool,
            Some(uid),
            Some(&user.email),
            Some(client_ip),
            &["full"],
        )
        .await?
        .is_some()
    {
        let mut res = (
            StatusCode::FORBIDDEN,
            "Account is not permitted to sign in.",
        )
            .into_response();
        if let Some(hv) = clear_pending_hv {
            res.headers_mut().append(header::SET_COOKIE, hv);
        }
        return Ok(res);
    }

    let allowed_cidrs = bw_db::v15::IpAllowlistRepo::get_allowed_cidrs(&state.pool, uid).await?;
    if !bw_core::ip_allowlist::ip_matches_allowlist(client_ip, &allowed_cidrs) {
        let mut res = (
            StatusCode::FORBIDDEN,
            "Sign-in from this IP address is not permitted by your account IP allowlist.",
        )
            .into_response();
        if let Some(hv) = clear_pending_hv {
            res.headers_mut().append(header::SET_COOKIE, hv);
        }
        return Ok(res);
    }

    let user_agent = sanitize_user_agent(&headers);
    let target = challenge
        .next_url
        .filter(|n| state.urls.is_safe_next_url(n))
        .unwrap_or_else(|| state.urls.url_for("/"));
    let mut res = create_session_response(
        &state,
        &user,
        false,
        challenge.remember_me,
        client_ip,
        &user_agent,
        &target,
    )
    .await?;
    if let Some(hv) = clear_pending_hv {
        res.headers_mut().append(header::SET_COOKIE, hv);
    }
    Ok(res)
}

pub async fn totp_setup_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, WebError> {
    let Some(sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let uid = sess.user.user_id();
    let existing = AuthRepo::get_user_totp(&state.pool, uid).await?;
    if existing.as_ref().is_some_and(|rec| rec.enabled) {
        // Never overwrite or disable an active 2FA secret on GET!
        return Ok(Redirect::to(&state.urls.url_for("/settings/account")).into_response());
    }

    let settings = SettingsRepo::load_all(&state.pool).await?;
    // Reuse an existing unconfirmed pending secret across page reloads so scanned QR codes
    // do not silently desync.
    let secret = if let Some(pending) = existing
        && let Ok((decrypted, _)) =
            decrypt_totp_secret_with_keyring(&state.totp_keyring, uid, &pending.secret_encrypted)
    {
        decrypted
    } else {
        let fresh = generate_totp_secret().to_vec();
        let enc = encrypt_totp_secret_with_keyring(&state.totp_keyring, uid, &fresh)
            .map_err(|e| WebError::Internal(e.to_string()))?;
        if !AuthRepo::upsert_pending_totp(&state.pool, uid, &enc).await? {
            return Ok(Redirect::to(&state.urls.url_for("/settings/account")).into_response());
        }
        fresh
    };

    let uri = build_otpauth_uri(&settings.site_name, &sess.user.username, &secret);
    let qr_svg = render_qr_svg(&uri)?;
    let secret_b32 = base32_encode(&secret);

    let html = render_totp_setup(
        &state,
        &settings.site_name,
        nonce.0,
        &sess,
        qr_svg,
        secret_b32,
        None,
        None,
    )?;
    let mut res = Html(html).into_response();
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    res.headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Cookie"));
    Ok(res)
}

pub async fn totp_setup_post(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<TotpSetupForm>,
) -> Result<Response, WebError> {
    let Some(sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, &sess, form._csrf.as_deref())?;
    if let Some(retry) = state.rate_limiter.check_and_record_ip_2fa(client_ip) {
        return Err(WebError::TooManyRequests {
            retry_after: retry,
            message: "Too many 2FA verification attempts. Please wait and try again.".to_string(),
        });
    }

    let settings = SettingsRepo::load_all(&state.pool).await?;
    let uid = sess.user.user_id();
    let Some(rec) = AuthRepo::get_user_totp(&state.pool, uid).await? else {
        return Err(WebError::BadRequest(
            "No pending TOTP enrollment found; reload the setup page.".to_string(),
        ));
    };
    if rec.enabled {
        return Err(WebError::BadRequest(
            "Two-factor authentication is already enabled on this account.".to_string(),
        ));
    }
    let (secret, _) =
        decrypt_totp_secret_with_keyring(&state.totp_keyring, uid, &rec.secret_encrypted)
            .map_err(|e| WebError::Internal(e.to_string()))?;

    let Some(matched_step) = verify_totp_code(&secret, &form.code, unix_now_secs(), None) else {
        let uri = build_otpauth_uri(&settings.site_name, &sess.user.username, &secret);
        let qr_svg = render_qr_svg(&uri)?;
        let html = render_totp_setup(
            &state,
            &settings.site_name,
            nonce.0,
            &sess,
            qr_svg,
            base32_encode(&secret),
            Some("Verification code did not match. Check device clock and try again.".to_string()),
            None,
        )?;
        let mut res = (StatusCode::BAD_REQUEST, Html(html)).into_response();
        res.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        res.headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Cookie"));
        return Ok(res);
    };

    let recovery_codes = generate_recovery_codes();
    let hashes: Vec<String> = recovery_codes
        .iter()
        .map(|c| hash_recovery_code_v2(&state.totp_key, uid, c))
        .collect();
    if !AuthRepo::enable_user_totp(&state.pool, uid, matched_step, &hashes).await? {
        return Err(WebError::BadRequest(
            "Two-factor authentication is already enabled on this account.".to_string(),
        ));
    }
    let _ = bw_db::moderation::AuditRepo::record(
        &state.pool,
        Some(uid),
        &sess.user.display_name,
        "user.totp_enabled",
        "user",
        Some(uid.0),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({}),
    )
    .await;

    // Revoke all pre-2FA sessions and mint a fresh rotated session (anti-session-fixation),
    // preserving the user's `remember_me` choice and device `User-Agent`.
    let user_agent = sanitize_user_agent(&headers);
    UserRepo::delete_user_sessions(&state.pool, uid).await?;
    let minted = mint_session(
        &state,
        MintSessionOptions {
            user_id: uid,
            is_2fa_enrollment_only: false,
            remember_me: sess.remember_me,
            client_ip,
            user_agent: &user_agent,
        },
    )
    .await?;

    let mut updated_sess = sess;
    updated_sess.session_id_hash = minted.session_id_hash;
    updated_sess.csrf_token = minted.csrf_token;
    updated_sess.is_2fa_enrollment_only = false;

    let html = render_totp_setup(
        &state,
        &settings.site_name,
        nonce.0,
        &updated_sess,
        String::new(),
        String::new(),
        None,
        Some(recovery_codes),
    )?;
    let mut res = Html(html).into_response();
    if let Ok(hv) = HeaderValue::from_str(&minted.cookie_header) {
        res.headers_mut().append(header::SET_COOKIE, hv);
    }
    Ok(res)
}

pub async fn register_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, WebError> {
    if auth.session.is_some() {
        return Ok(Redirect::to(&state.urls.url_for("/")).into_response());
    }
    let settings = SettingsRepo::load_all(&state.pool).await?;
    if settings.registration_mode == RegistrationMode::Closed {
        return Err(WebError::Forbidden(
            "Public registration is currently closed.".to_string(),
        ));
    }
    let sig = sign_form_timestamp(&state.form_hmac_key, unix_now_secs());
    let qa = bw_db::v159_admin::AdminControlRepo::list_active_qa_challenges(&state.pool)
        .await
        .ok()
        .and_then(|mut v| {
            if v.is_empty() {
                None
            } else {
                Some(v.remove(0))
            }
        });
    let html = render_register_with_qa(
        &state,
        &settings.site_name,
        nonce.0,
        settings.registration_mode == RegistrationMode::InviteOnly,
        sig,
        qa.as_ref().map(|c| c.id),
        qa.as_ref().map(|c| c.question.clone()),
        None,
        None,
    )?;
    Ok(Html(html).into_response())
}

pub async fn register_post(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<RegisterForm>,
) -> Result<Response, WebError> {
    verify_optional_same_origin(&state, &headers)?;
    let user_agent = sanitize_user_agent(&headers);
    let settings = SettingsRepo::load_all(&state.pool).await?;
    if settings.registration_mode == RegistrationMode::Closed {
        return Err(WebError::Forbidden(
            "Public registration is currently closed.".to_string(),
        ));
    }
    if let Some(retry) = state.rate_limiter.check_and_record_ip_register(client_ip) {
        return Err(WebError::TooManyRequests {
            retry_after: retry,
            message: "Too many registration attempts from your IP.".to_string(),
        });
    }

    let invite_required = settings.registration_mode == RegistrationMode::InviteOnly;
    let new_sig = sign_form_timestamp(&state.form_hmac_key, unix_now_secs());

    // 1. Anti-spam checks: honeypot + HMAC timestamp minimum delay
    if form
        .website_hp
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        return Err(WebError::BadRequest(
            "Registration submission rejected by anti-spam check.".to_string(),
        ));
    }
    let min_secs = state.config.security.register_min_submit_seconds;
    if min_secs > 0 {
        let Some(sig) = form.issued_at_sig.as_deref() else {
            return Err(WebError::BadRequest(
                "Missing registration timing token; please reload the form.".to_string(),
            ));
        };
        let Some(issued_ts) = verify_form_timestamp(&state.form_hmac_key, sig) else {
            return Err(WebError::BadRequest(
                "Invalid registration timing token; please reload the form.".to_string(),
            ));
        };
        if (unix_now_secs() as i64 - issued_ts) < min_secs {
            return Err(WebError::BadRequest(
                "Form submitted too quickly; please wait a moment and try again.".to_string(),
            ));
        }
    }

    let username = form.username.trim().to_string();
    let email = form.email.trim().to_string();
    let display_name = form
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| username.clone(), ToOwned::to_owned);

    if let Err(e) = validate_username(&username) {
        let html = render_register(
            &state,
            &settings.site_name,
            nonce.0,
            invite_required,
            new_sig,
            Some(e.to_string()),
            None,
        )?;
        return Ok((StatusCode::BAD_REQUEST, Html(html)).into_response());
    }
    if !email.contains('@') || email.len() > 254 {
        let html = render_register(
            &state,
            &settings.site_name,
            nonce.0,
            invite_required,
            new_sig,
            Some("Please provide a valid email address.".to_string()),
            None,
        )?;
        return Ok((StatusCode::BAD_REQUEST, Html(html)).into_response());
    }
    if bw_db::v159_admin::is_email_domain_blocked(&email, &settings.blocked_email_domains) {
        let html = render_register(
            &state,
            &settings.site_name,
            nonce.0,
            invite_required,
            new_sig,
            Some("Registrations from that email domain are not permitted.".to_string()),
            None,
        )?;
        return Ok((StatusCode::BAD_REQUEST, Html(html)).into_response());
    }
    // Anti-Spam Q&A challenge check (BP-047)
    let active_qas = bw_db::v159_admin::AdminControlRepo::list_active_qa_challenges(&state.pool)
        .await
        .unwrap_or_default();
    if !active_qas.is_empty() {
        let qa_ok = if let (Some(qid), Some(ans)) = (form.qa_id, form.qa_answer.as_deref()) {
            bw_db::v159_admin::AdminControlRepo::verify_qa_answer(&state.pool, qid, ans)
                .await
                .unwrap_or(false)
        } else {
            false
        };
        if !qa_ok {
            let first = &active_qas[0];
            let html = render_register_with_qa(
                &state,
                &settings.site_name,
                nonce.0,
                invite_required,
                new_sig,
                Some(first.id),
                Some(first.question.clone()),
                Some("Verification question answer was incorrect. Please try again.".to_string()),
                None,
            )?;
            return Ok((StatusCode::BAD_REQUEST, Html(html)).into_response());
        }
    }
    let password = Zeroizing::new(form.password);
    if let Err(e) = validate_password_policy(&password) {
        let html = render_register(
            &state,
            &settings.site_name,
            nonce.0,
            invite_required,
            new_sig,
            Some(e.to_string()),
            None,
        )?;
        return Ok((StatusCode::BAD_REQUEST, Html(html)).into_response());
    }

    // Check active registration/full bans
    if let Some((reason, _)) = AuthRepo::find_active_ban(
        &state.pool,
        None,
        Some(&email),
        Some(client_ip),
        &["full", "register_only"],
    )
    .await?
    {
        return Err(WebError::Forbidden(format!(
            "Registration blocked: {reason}"
        )));
    }

    let invite_hash = if invite_required {
        let raw_inv = form.invite_code.as_deref().map(str::trim).unwrap_or("");
        if raw_inv.is_empty() {
            let html = render_register(
                &state,
                &settings.site_name,
                nonce.0,
                invite_required,
                new_sig,
                Some("An invite code is required to register.".to_string()),
                None,
            )?;
            return Ok((StatusCode::BAD_REQUEST, Html(html)).into_response());
        }
        Some(sha256_bytes(raw_inv))
    } else {
        None
    };

    let _permit = tokio::time::timeout(StdDuration::from_secs(2), state.hash_semaphore.acquire())
        .await
        .map_err(|_| WebError::ServiceUnavailable {
            retry_after: 5,
            message: "Server busy; please retry shortly.".to_string(),
        })?
        .map_err(|_| WebError::Internal("semaphore closed".to_string()))?;

    let cfg = state.argon2_config;
    let pw_hash = tokio::task::spawn_blocking(move || hash_password(&password, cfg))
        .await
        .map_err(|e| WebError::Internal(e.to_string()))?
        .map_err(|e| WebError::BadRequest(e.to_string()))?;

    let initial_status = if settings.require_email_verification {
        AccountStatus::PendingEmail
    } else if settings.registration_mode == RegistrationMode::Approval {
        AccountStatus::PendingApproval
    } else {
        AccountStatus::Active
    };

    let created = UserRepo::create_registered_user(
        &state.pool,
        NewUserInput {
            username,
            display_name,
            email,
            password_hash: pw_hash,
            password_scheme: PasswordScheme::Argon2id,
            status: initial_status,
            primary_group_id: REGISTERED_GROUP_ID,
            default_post_format: settings.default_post_format,
            unread_lookback_days: settings.unread_lookback_days,
        },
        invite_hash.as_deref(),
    )
    .await;

    let user = match created {
        Ok(u) => u,
        Err(bw_db::error::DbError::InvalidInput(msg)) => {
            let html = render_register(
                &state,
                &settings.site_name,
                nonce.0,
                invite_required,
                new_sig,
                Some(msg),
                None,
            )?;
            return Ok((StatusCode::BAD_REQUEST, Html(html)).into_response());
        }
        Err(e) => return Err(e.into()),
    };

    if initial_status == AccountStatus::PendingEmail {
        let verify_raw = random_token_b64();
        let verify_hash = sha256_bytes(&verify_raw);
        AuthRepo::create_auth_token(
            &state.pool,
            &verify_hash,
            user.user_id(),
            "email_verify",
            serde_json::json!({}),
            Utc::now() + Duration::hours(24),
        )
        .await?;
        let html = render_register(
            &state,
            &settings.site_name,
            nonce.0,
            invite_required,
            new_sig,
            None,
            Some("Account created. Please check your email to verify your address.".to_string()),
        )?;
        return Ok((StatusCode::CREATED, Html(html)).into_response());
    }

    if initial_status == AccountStatus::PendingApproval {
        let _ = state.live_tx.send(crate::state::LiveEvent::ModQueueUpdate {
            delta: 1,
            kind: "user_approval".to_string(),
        });
        let html = render_register(
            &state,
            &settings.site_name,
            nonce.0,
            invite_required,
            new_sig,
            None,
            Some("Account created and queued for moderator approval.".to_string()),
        )?;
        return Ok((StatusCode::CREATED, Html(html)).into_response());
    }

    // Open active account: sign in directly with fresh session
    create_session_response(
        &state,
        &user,
        false,
        false,
        client_ip,
        &user_agent,
        &state.urls.url_for("/"),
    )
    .await
}

pub async fn verify_email_get(
    State(state): State<AppState>,
    Query(q): Query<TokenQuery>,
) -> Result<Response, WebError> {
    let raw = q.token.as_deref().map(str::trim).unwrap_or("");
    if raw.is_empty() {
        return Err(WebError::BadRequest(
            "Missing verification token.".to_string(),
        ));
    }
    let token_hash = sha256_bytes(raw);
    let Some(tok) = AuthRepo::consume_auth_token(&state.pool, &token_hash, "email_verify").await?
    else {
        return Err(WebError::BadRequest(
            "Verification link is invalid or expired.".to_string(),
        ));
    };

    let settings = SettingsRepo::load_all(&state.pool).await?;
    let next_status = if settings.registration_mode == RegistrationMode::Approval {
        AccountStatus::PendingApproval
    } else {
        AccountStatus::Active
    };
    UserRepo::update_status(&state.pool, UserId(tok.user_id), next_status).await?;
    Ok(Redirect::to(&state.urls.url_for("/login")).into_response())
}

pub async fn password_reset_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
) -> Result<Response, WebError> {
    let settings = SettingsRepo::load_all(&state.pool).await?;
    let html = render_password_reset(&state, &settings.site_name, nonce.0, None, None)?;
    Ok(Html(html).into_response())
}

pub async fn password_reset_post(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Form(form): Form<PasswordResetReqForm>,
) -> Result<Response, WebError> {
    let settings = SettingsRepo::load_all(&state.pool).await?;
    let email = form.email.trim();
    if let Some(user) = UserRepo::find_by_username_or_email(&state.pool, email).await?
        && user.email.eq_ignore_ascii_case(email)
        && user.account_status() == AccountStatus::Active
    {
        let raw_tok = random_token_b64();
        let tok_hash = sha256_bytes(&raw_tok);
        let _ = AuthRepo::create_auth_token(
            &state.pool,
            &tok_hash,
            user.user_id(),
            "password_reset",
            serde_json::json!({}),
            Utc::now() + Duration::hours(1),
        )
        .await;
    }

    // Always identical neutral response (anti-enumeration)
    let html = render_password_reset(
        &state,
        &settings.site_name,
        nonce.0,
        Some(
            "If an active account matches that email, reset instructions have been issued."
                .to_string(),
        ),
        None,
    )?;
    Ok(Html(html).into_response())
}

pub async fn password_reset_confirm_post(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Form(form): Form<PasswordResetConfirmForm>,
) -> Result<Response, WebError> {
    let settings = SettingsRepo::load_all(&state.pool).await?;
    let pw = Zeroizing::new(form.new_password);
    if let Err(e) = validate_password_policy(&pw) {
        let html = render_password_reset(
            &state,
            &settings.site_name,
            nonce.0,
            None,
            Some(e.to_string()),
        )?;
        return Ok((StatusCode::BAD_REQUEST, Html(html)).into_response());
    }

    let tok_hash = sha256_bytes(form.token.trim());
    let Some(tok) = AuthRepo::consume_auth_token(&state.pool, &tok_hash, "password_reset").await?
    else {
        return Err(WebError::BadRequest(
            "Password reset token is invalid or expired.".to_string(),
        ));
    };

    let _permit = state
        .hash_semaphore
        .acquire()
        .await
        .map_err(|_| WebError::Internal("semaphore closed".to_string()))?;
    let cfg = state.argon2_config;
    let new_hash = tokio::task::spawn_blocking(move || hash_password(&pw, cfg))
        .await
        .map_err(|e| WebError::Internal(e.to_string()))?
        .map_err(|e| WebError::Internal(e.to_string()))?;

    let uid = UserId(tok.user_id);
    UserRepo::upgrade_password_hash(&state.pool, uid, &new_hash).await?;
    UserRepo::delete_user_sessions(&state.pool, uid).await?;

    Ok(Redirect::to(&state.urls.url_for("/login")).into_response())
}

async fn handle_failed_login(
    state: &AppState,
    site_name: &str,
    nonce: String,
    client_ip: std::net::IpAddr,
    lower_ident: &str,
    next_url: Option<String>,
    registration_open: bool,
) -> Result<Response, WebError> {
    state.rate_limiter.record_ip_login_failure(client_ip);
    let (_b_rem, _c_rem) = record_layer_b_and_c_failure(&state.pool, client_ip, lower_ident).await;
    tracing::warn!(
        event = "auth.login_failed",
        client_ip = %client_ip,
        reason = "invalid_credentials",
        "authentication failed"
    );
    let html = render_login(
        state,
        site_name,
        nonce,
        Some("Invalid username/email or password.".to_string()),
        next_url,
        registration_open,
    )?;
    Ok((StatusCode::UNAUTHORIZED, Html(html)).into_response())
}

fn render_status_blocked(
    state: &AppState,
    site_name: &str,
    nonce: String,
    reason: &str,
    next_url: Option<String>,
    registration_open: bool,
) -> Result<Response, WebError> {
    let html = render_login(
        state,
        site_name,
        nonce,
        Some(reason.to_string()),
        next_url,
        registration_open,
    )?;
    Ok((StatusCode::FORBIDDEN, Html(html)).into_response())
}

pub(crate) struct MintSessionOptions<'a> {
    pub user_id: UserId,
    pub is_2fa_enrollment_only: bool,
    pub remember_me: bool,
    pub client_ip: std::net::IpAddr,
    pub user_agent: &'a str,
}

pub(crate) struct MintedSession {
    pub session_id_hash: Vec<u8>,
    pub csrf_token: String,
    pub cookie_header: String,
}

async fn create_session_response(
    state: &AppState,
    user: &UserRecord,
    enrollment_only: bool,
    remember_me: bool,
    client_ip: std::net::IpAddr,
    user_agent: &str,
    redirect_to: &str,
) -> Result<Response, WebError> {
    let minted = mint_session(
        state,
        MintSessionOptions {
            user_id: user.user_id(),
            is_2fa_enrollment_only: enrollment_only,
            remember_me,
            client_ip,
            user_agent,
        },
    )
    .await?;
    let _ = UserRepo::update_last_login(&state.pool, user.user_id()).await;

    let mut res = Redirect::to(redirect_to).into_response();
    if let Ok(hv) = HeaderValue::from_str(&minted.cookie_header) {
        res.headers_mut().append(header::SET_COOKIE, hv);
    }
    Ok(res)
}

pub(crate) async fn mint_session(
    state: &AppState,
    opts: MintSessionOptions<'_>,
) -> Result<MintedSession, WebError> {
    let raw_token = random_token_b64();
    let token_hash = sha256_bytes(&raw_token);
    let mut csrf_secret = [0u8; 32];
    OsRng.fill_bytes(&mut csrf_secret);
    let csrf_token = URL_SAFE_NO_PAD.encode(csrf_secret);

    let (idle_days, hard_days, max_age_secs) = if opts.remember_me {
        (30i64, 90i64, 30 * 86_400)
    } else {
        (1i64, 7i64, 86_400)
    };
    let now = Utc::now();
    UserRepo::create_session(
        &state.pool,
        &token_hash,
        opts.user_id,
        &csrf_secret,
        opts.is_2fa_enrollment_only,
        opts.remember_me,
        Some(IpNetwork::from(opts.client_ip)),
        opts.user_agent,
        now + Duration::days(idle_days),
        now + Duration::days(hard_days),
    )
    .await?;

    let cookie_name = session_cookie_name(&state.urls);
    let cookie_header = build_set_cookie(&state.urls, cookie_name, &raw_token, max_age_secs);
    Ok(MintedSession {
        session_id_hash: token_hash,
        csrf_token,
        cookie_header,
    })
}

fn default_theme_meta(state: &AppState) -> ThemeViewMeta {
    let mut theme = state.themes.load().resolve_theme(&ThemeResolutionInput {
        is_admin_route: false,
        viewer_is_admin: false,
        allow_user_selection: false,
        site_default_theme: "default",
        site_default_scheme: "auto",
        ..Default::default()
    });
    state.attach_dev_switcher(&mut theme, None);
    theme
}

fn render_login(
    state: &AppState,
    site_name: &str,
    csp_nonce: String,
    error: Option<String>,
    next_url: Option<String>,
    registration_open: bool,
) -> Result<String, WebError> {
    render_login_with_oidc(
        state,
        site_name,
        csp_nonce,
        error,
        next_url,
        registration_open,
        Vec::new(),
    )
}

fn render_login_with_oidc(
    state: &AppState,
    site_name: &str,
    csp_nonce: String,
    error: Option<String>,
    next_url: Option<String>,
    registration_open: bool,
    oidc_providers: Vec<OidcLoginButton>,
) -> Result<String, WebError> {
    let theme = default_theme_meta(state);
    let tid = theme.id.clone();
    Ok(state.themes.load().render(
        &tid,
        "pages/login.html",
        LoginCtx {
            site: SiteChrome {
                name: site_name.to_string(),
                tagline: if state.allow_guest_access.load(Ordering::Relaxed) {
                    "Community Forum".to_string()
                } else {
                    "Private Community".to_string()
                },
            },
            theme,
            page_title: "Sign In".to_string(),
            csp_nonce,
            csrf_token: String::new(),
            viewer_authenticated: false,
            viewer_is_admin: false,
            error,
            next_url,
            registration_open,
            oidc_providers,
        },
    )?)
}

fn render_two_fa(
    state: &AppState,
    site_name: &str,
    csp_nonce: String,
    error: Option<String>,
) -> Result<String, WebError> {
    let theme = default_theme_meta(state);
    let tid = theme.id.clone();
    Ok(state.themes.load().render(
        &tid,
        "pages/two_factor.html",
        TwoFaCtx {
            site: SiteChrome {
                name: site_name.to_string(),
                tagline: "Two-Factor Verification".to_string(),
            },
            theme,
            page_title: "Two-Factor Authentication".to_string(),
            csp_nonce,
            csrf_token: String::new(),
            viewer_authenticated: false,
            viewer_is_admin: false,
            error,
        },
    )?)
}

#[allow(clippy::too_many_arguments)]
fn render_totp_setup(
    state: &AppState,
    site_name: &str,
    csp_nonce: String,
    sess: &crate::auth_middleware::AuthenticatedSession,
    qr_svg: String,
    secret_b32: String,
    error: Option<String>,
    recovery_codes: Option<Vec<String>>,
) -> Result<String, WebError> {
    let theme = default_theme_meta(state);
    let tid = theme.id.clone();
    Ok(state.themes.load().render(
        &tid,
        "pages/totp_setup.html",
        TotpSetupCtx {
            site: SiteChrome {
                name: site_name.to_string(),
                tagline: "Account Security".to_string(),
            },
            theme,
            page_title: "Set Up Two-Factor Authentication".to_string(),
            csp_nonce,
            csrf_token: sess.csrf_token.clone(),
            viewer_authenticated: true,
            viewer_is_admin: sess.identity.is_admin,
            qr_svg,
            secret_b32,
            error,
            recovery_codes,
        },
    )?)
}

fn render_register(
    state: &AppState,
    site_name: &str,
    csp_nonce: String,
    invite_required: bool,
    issued_at_sig: String,
    error: Option<String>,
    notice: Option<String>,
) -> Result<String, WebError> {
    render_register_with_qa(
        state,
        site_name,
        csp_nonce,
        invite_required,
        issued_at_sig,
        None,
        None,
        error,
        notice,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_register_with_qa(
    state: &AppState,
    site_name: &str,
    csp_nonce: String,
    invite_required: bool,
    issued_at_sig: String,
    qa_id: Option<i64>,
    qa_question: Option<String>,
    error: Option<String>,
    notice: Option<String>,
) -> Result<String, WebError> {
    let theme = default_theme_meta(state);
    let tid = theme.id.clone();
    Ok(state.themes.load().render(
        &tid,
        "pages/register.html",
        RegisterCtx {
            site: SiteChrome {
                name: site_name.to_string(),
                tagline: "Registration".to_string(),
            },
            theme,
            page_title: "Register".to_string(),
            csp_nonce,
            csrf_token: String::new(),
            viewer_authenticated: false,
            viewer_is_admin: false,
            invite_required,
            issued_at_sig,
            qa_id,
            qa_question,
            error,
            notice,
        },
    )?)
}

fn render_password_reset(
    state: &AppState,
    site_name: &str,
    csp_nonce: String,
    notice: Option<String>,
    error: Option<String>,
) -> Result<String, WebError> {
    let theme = default_theme_meta(state);
    let tid = theme.id.clone();
    Ok(state.themes.load().render(
        &tid,
        "pages/password_reset.html",
        PasswordResetCtx {
            site: SiteChrome {
                name: site_name.to_string(),
                tagline: "Account Recovery".to_string(),
            },
            theme,
            page_title: "Reset Password".to_string(),
            csp_nonce,
            csrf_token: String::new(),
            viewer_authenticated: false,
            viewer_is_admin: false,
            notice,
            error,
        },
    )?)
}

fn render_qr_svg(uri: &str) -> Result<String, WebError> {
    let code = QrCode::new(uri.as_bytes()).map_err(|e| WebError::Internal(e.to_string()))?;
    Ok(code
        .render()
        .min_dimensions(180, 180)
        .dark_color(svg::Color("#111111"))
        .light_color(svg::Color("#ffffff"))
        .build())
}

fn random_token_b64() -> String {
    let mut raw = [0u8; 32];
    OsRng.fill_bytes(&mut raw);
    URL_SAFE_NO_PAD.encode(raw)
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn sign_form_timestamp(key: &[u8; 32], unix_secs: u64) -> String {
    type HmacSha256 = Hmac<Sha256>;
    match HmacSha256::new_from_slice(key) {
        Ok(mut mac) => {
            mac.update(b"bw:regts:v1:");
            mac.update(&unix_secs.to_be_bytes());
            let sig = hex::encode(mac.finalize().into_bytes());
            format!("{unix_secs}:{sig}")
        }
        Err(_) => format!("{unix_secs}:invalid"),
    }
}

fn verify_form_timestamp(key: &[u8; 32], token: &str) -> Option<i64> {
    let (ts_str, sig_hex) = token.split_once(':')?;
    let ts_u64 = ts_str.parse::<u64>().ok()?;
    let expected = sign_form_timestamp(key, ts_u64);
    let (_, expected_hex) = expected.split_once(':')?;
    if sig_hex.len() == expected_hex.len()
        && bool::from(sig_hex.as_bytes().ct_eq(expected_hex.as_bytes()))
    {
        i64::try_from(ts_u64).ok()
    } else {
        None
    }
}

#[derive(Debug, Deserialize)]
pub struct DevSwitchUserForm {
    pub username: String,
    pub return_to: Option<String>,
}

/// Dev-only quick user switcher (`POST /__dev/switch-user`).
/// Only active when launched with `--dev-switcher` on loopback; never enabled by config.
pub async fn dev_switch_user_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<DevSwitchUserForm>,
) -> Result<Response, WebError> {
    if !state.dev_switcher_enabled {
        return Err(WebError::NotFound("Not found".to_string()));
    }

    let expected_origin = url::Url::parse(&state.urls.public_url)
        .map_err(|_| WebError::Internal("invalid public_url".to_string()))?
        .origin()
        .ascii_serialization();

    if let Some(raw_src) = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .or_else(|| headers.get(header::REFERER).and_then(|v| v.to_str().ok()))
    {
        let Ok(parsed) = url::Url::parse(raw_src) else {
            return Err(WebError::Forbidden(
                "Cross-origin dev switch rejected.".to_string(),
            ));
        };
        if !parsed
            .origin()
            .ascii_serialization()
            .eq_ignore_ascii_case(&expected_origin)
        {
            return Err(WebError::Forbidden(
                "Cross-origin dev switch rejected.".to_string(),
            ));
        }
    }

    if let Some(ref sess) = auth.session {
        let _ = UserRepo::delete_session(&state.pool, &sess.session_id_hash).await;
    }

    let home_url = state.urls.url_for("/");
    let candidate = form
        .return_to
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty() && state.urls.is_safe_next_url(r))
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| home_url.clone());

    let rel_target = candidate
        .strip_prefix(&state.urls.base_path)
        .unwrap_or(&candidate);
    let target_username = form.username.trim();
    let cookie_name = session_cookie_name(&state.urls);

    if target_username.is_empty() {
        let final_redirect = if rel_target.starts_with("/admin")
            || rel_target.starts_with("/mod")
            || rel_target.starts_with("/settings")
            || rel_target.starts_with("/messages")
        {
            home_url
        } else {
            candidate
        };
        let mut res = Redirect::to(&final_redirect).into_response();
        if let Ok(hv) = HeaderValue::from_str(&build_clear_cookie(&state.urls, cookie_name)) {
            res.headers_mut().append(header::SET_COOKIE, hv);
        }
        return Ok(res);
    }

    let Some(user) = UserRepo::find_by_username_ci(&state.pool, target_username).await? else {
        return Err(WebError::NotFound(format!(
            "Dev switcher user '{target_username}' not found"
        )));
    };
    if user.account_status() != AccountStatus::Active {
        return Err(WebError::NotFound(format!(
            "Dev switcher user '{target_username}' is not active"
        )));
    }

    let user_agent = sanitize_user_agent(&headers);
    let minted = mint_session(
        &state,
        MintSessionOptions {
            user_id: user.user_id(),
            is_2fa_enrollment_only: false,
            remember_me: true,
            client_ip,
            user_agent: &user_agent,
        },
    )
    .await?;
    let _ = UserRepo::update_last_login(&state.pool, user.user_id()).await;

    let is_admin = user.primary_group_id == 1;
    let is_staff = is_admin || user.primary_group_id == 2;
    let final_redirect = if (rel_target.starts_with("/admin") && !is_admin)
        || (rel_target.starts_with("/mod") && !is_staff)
    {
        home_url
    } else {
        candidate
    };

    let mut res = Redirect::to(&final_redirect).into_response();
    if let Ok(hv) = HeaderValue::from_str(&minted.cookie_header) {
        res.headers_mut().append(header::SET_COOKIE, hv);
    }
    Ok(res)
}
