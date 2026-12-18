//! User settings handlers (`/settings/account`, `/settings/profile`, `/settings/preferences`, `/settings/sessions`).

use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use bw_bbcode::{RenderContext, render_bbcode, render_markdown};
use bw_core::password::{hash_password, verify_password};
use bw_core::totp::{
    decrypt_totp_secret_with_keyring, generate_recovery_codes, hash_recovery_code_v2,
    recovery_code_candidate_hashes, verify_totp_code,
};
use bw_core::types::{BodyFormat, PasswordScheme};
use bw_db::auth::AuthRepo;
use bw_db::beyond::PasskeyRepo;
use bw_db::moderation::AuditRepo;
use bw_db::profile::ProfileRepo;
use bw_db::users::UserRepo;
use bw_db::wave2::DataExportRepo;
use hmac::{Hmac, Mac};
use rand::RngCore as _;
use rand::rngs::OsRng;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use sqlx::types::ipnetwork::IpNetwork;
use zeroize::Zeroizing;

use crate::auth_handlers::{MintSessionOptions, mint_session};
use crate::auth_middleware::{AuthContext, sanitize_user_agent, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::error::WebError;
use crate::forum_handlers::{SiteChrome, fmt_time, load_viewer_context, resolve_page_theme};
use crate::security_headers::CspNonce;
use crate::state::AppState;

type HmacSha256 = Hmac<Sha256>;

fn session_hmac_id(key: &[u8; 32], session_hash: &[u8]) -> String {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key)
        .unwrap_or_else(|_| unreachable!("HMAC accepts 32-byte key"));
    mac.update(session_hash);
    hex::encode(mac.finalize().into_bytes())
}

#[derive(Debug, Deserialize)]
pub struct AccountSettingsForm {
    pub _csrf: Option<String>,
    pub action: String,
    pub current_password: Option<String>,
    pub new_password: Option<String>,
    pub totp_code: Option<String>,
    pub email: Option<String>,
    pub allowed_login_cidrs: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PreferencesForm {
    pub _csrf: Option<String>,
    pub action: Option<String>,
    pub theme_id: Option<String>,
    pub color_scheme: Option<String>,
    pub timezone: Option<String>,
    pub default_post_format: Option<String>,
    pub composer_mode: Option<String>,
    pub live_updates_mode: Option<String>,
    pub desktop_notifications_present: Option<String>,
    pub desktop_notifications: Option<String>,
    pub posts_per_page: Option<String>,
    pub hide_signatures: Option<String>,
    pub hide_avatars: Option<String>,
    pub hide_online: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub unignore_user_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct SessionsForm {
    pub _csrf: Option<String>,
    pub action: String,
    pub session_tag: Option<String>,
}

pub async fn settings_root_get(State(state): State<AppState>) -> Redirect {
    Redirect::to(&state.urls.url_for("/settings/profile"))
}

pub async fn settings_account_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    render_settings_account(&state, &nonce, sess, client_ip, None, None, None).await
}

async fn render_settings_account(
    state: &AppState,
    nonce: &CspNonce,
    sess: &crate::auth_middleware::AuthenticatedSession,
    client_ip: std::net::IpAddr,
    notice: Option<String>,
    error: Option<String>,
    new_feed_token: Option<String>,
) -> Result<Response, WebError> {
    render_settings_account_with_codes(
        state,
        nonce,
        sess,
        client_ip,
        notice,
        error,
        new_feed_token,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn render_settings_account_with_codes(
    state: &AppState,
    nonce: &CspNonce,
    sess: &crate::auth_middleware::AuthenticatedSession,
    client_ip: std::net::IpAddr,
    notice: Option<String>,
    error: Option<String>,
    new_feed_token: Option<String>,
    new_recovery_codes: Option<Vec<String>>,
) -> Result<Response, WebError> {
    let auth_ctx = AuthContext {
        session: Some(sess.clone()),
    };
    let ctx = load_viewer_context(state, &auth_ctx).await?;
    let totp = AuthRepo::get_user_totp(&state.pool, sess.user.user_id()).await?;
    let totp_enabled = totp.is_some_and(|t| t.enabled);
    let recovery_codes_remaining = if totp_enabled {
        AuthRepo::count_unused_recovery_codes(&state.pool, sess.user.user_id()).await?
    } else {
        0
    };
    let passkeys = PasskeyRepo::list_for_user(&state.pool, sess.user.user_id()).await?;
    let passkeys_vm: Vec<serde_json::Value> = passkeys
        .into_iter()
        .map(|pk| {
            let alg_label = match pk.algorithm {
                -35 => "ES384 (P-384)",
                -7 => "ES256 (P-256)",
                -257 => "RS256",
                _ => "COSE",
            };
            serde_json::json!({
                "id": pk.id,
                "label": pk.label,
                "algorithm": alg_label,
                "created_label": pk.created_at.format("%Y-%m-%d").to_string(),
                "last_used_label": pk.last_used_at.map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string()),
            })
        })
        .collect();
    let data_exports = DataExportRepo::list_for_user(&state.pool, sess.user.user_id()).await?;
    let data_exports_vm: Vec<serde_json::Value> = data_exports
        .into_iter()
        .map(|ex| {
            let size_kb = (ex.byte_size + 1023) / 1024;
            serde_json::json!({
                "id": ex.id,
                "status": ex.status,
                "size_label": format!("{size_kb} KB"),
                "created_label": fmt_time(ex.created_at).1,
                "download_url": state.urls.url_for(&format!("/settings/account/export/{}", ex.id)),
                "error_message": ex.error_message,
            })
        })
        .collect();

    let has_feed_token: Option<i64> =
        sqlx::query_scalar("SELECT user_id FROM user_feed_tokens WHERE user_id = $1")
            .bind(sess.user.id)
            .fetch_optional(&state.pool)
            .await
            .map_err(bw_db::error::DbError::from)?;
    let allowed_login_cidrs =
        bw_db::v15::IpAllowlistRepo::get_allowed_cidrs(&state.pool, sess.user.user_id()).await?;
    let (oidc_identities_vm, oidc_link_providers_vm) = if ctx.settings.feature_oidc_login {
        let linked =
            bw_db::v159_oidc::OidcRepo::list_user_identities(&state.pool, sess.user.user_id())
                .await
                .unwrap_or_default();
        let enabled = bw_db::v159_oidc::OidcRepo::list_enabled_providers(&state.pool)
            .await
            .unwrap_or_default();
        let linked_vms: Vec<serde_json::Value> = linked
            .iter()
            .map(|id| {
                serde_json::json!({
                    "id": id.id,
                    "provider_name": id.provider_name,
                    "subject": id.subject,
                    "email": id.email,
                })
            })
            .collect();
        let prov_vms: Vec<serde_json::Value> = enabled
            .into_iter()
            .map(|p| {
                serde_json::json!({
                    "slug": p.slug,
                    "display_name": p.display_name,
                    "link_url": state.urls.url_for(&format!("/auth/oidc/{}/start?mode=link", p.slug)),
                })
            })
            .collect();
        (linked_vms, prov_vms)
    } else {
        (Vec::new(), Vec::new())
    };

    let theme = resolve_page_theme(state, &ctx, &auth_ctx, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/settings_account.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Account Settings".to_string() },
            "theme": theme,
            "page_title": "Account Settings",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "email": sess.user.email,
            "totp_enabled": totp_enabled,
            "recovery_codes_remaining": recovery_codes_remaining,
            "new_recovery_codes": new_recovery_codes,
            "passkeys": passkeys_vm,
            "data_exports": data_exports_vm,
            "has_feed_token": has_feed_token.is_some(),
            "new_feed_token": new_feed_token,
            "current_client_ip": client_ip.to_string(),
            "allowed_login_cidrs_text": allowed_login_cidrs.join("\n"),
            "feature_ip_allowlist": ctx.settings.feature_ip_allowlist,
            "feature_oidc_login": ctx.settings.feature_oidc_login,
            "oidc_identities": oidc_identities_vm,
            "oidc_link_providers": oidc_link_providers_vm,
            "notice": notice,
            "error": error,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn settings_account_post(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<AccountSettingsForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    match form.action.as_str() {
        "email" => {
            let new_email = form.email.as_deref().map(str::trim).unwrap_or("");
            if !new_email.contains('@') || new_email.len() < 3 {
                return render_settings_account(
                    &state,
                    &nonce,
                    sess,
                    client_ip,
                    None,
                    Some("Enter a valid email address.".to_string()),
                    None,
                )
                .await;
            }
            UserRepo::update_email(&state.pool, sess.user.user_id(), new_email).await?;
            let mut updated_sess = sess.clone();
            updated_sess.user.email = new_email.to_string();
            render_settings_account(
                &state,
                &nonce,
                &updated_sess,
                client_ip,
                Some("Email updated.".to_string()),
                None,
                None,
            )
            .await
        }
        "password" => {
            let cur = form.current_password.as_deref().unwrap_or("");
            let next_pw = form.new_password.as_deref().unwrap_or("");
            if next_pw.len() < 10 {
                return render_settings_account(
                    &state,
                    &nonce,
                    sess,
                    client_ip,
                    None,
                    Some("New password must be at least 10 characters.".to_string()),
                    None,
                )
                .await;
            }
            let scheme = sess.user.scheme();
            if scheme == PasswordScheme::Disabled {
                return Err(WebError::Forbidden(
                    "Password changes disabled.".to_string(),
                ));
            }
            let cur_zero = Zeroizing::new(cur.to_string());
            let verified = verify_password(
                &sess.user.username,
                &cur_zero,
                &sess.user.password_hash,
                scheme,
                state.argon2_config,
            );
            if !verified.valid {
                return render_settings_account(
                    &state,
                    &nonce,
                    sess,
                    client_ip,
                    None,
                    Some("Current password is incorrect.".to_string()),
                    None,
                )
                .await;
            }
            let next_zero = Zeroizing::new(next_pw.to_string());
            let new_hash = hash_password(&next_zero, state.argon2_config)
                .map_err(|e| WebError::Internal(e.to_string()))?;
            UserRepo::upgrade_password_hash(&state.pool, sess.user.user_id(), &new_hash).await?;
            // Spec #2 Section 4.1: revoke all existing sessions and rotate current session cookie
            // on password change (anti-session-fixation).
            UserRepo::delete_user_sessions(&state.pool, sess.user.user_id()).await?;
            let user_agent = sanitize_user_agent(&headers);
            let minted = mint_session(
                &state,
                MintSessionOptions {
                    user_id: sess.user.user_id(),
                    is_2fa_enrollment_only: sess.is_2fa_enrollment_only,
                    remember_me: sess.remember_me,
                    client_ip,
                    user_agent: &user_agent,
                },
            )
            .await?;
            let mut rotated_sess = sess.clone();
            rotated_sess.session_id_hash = minted.session_id_hash;
            rotated_sess.csrf_token = minted.csrf_token;
            let mut res = render_settings_account(
                &state,
                &nonce,
                &rotated_sess,
                client_ip,
                Some("Password updated and all other sessions revoked.".to_string()),
                None,
                None,
            )
            .await?;
            if let Ok(hv) = HeaderValue::from_str(&minted.cookie_header) {
                res.headers_mut().append(header::SET_COOKIE, hv);
            }
            Ok(res)
        }
        "rotate_feed_token" => {
            let mut raw_bytes = [0u8; 32];
            OsRng.fill_bytes(&mut raw_bytes);
            let raw_token = hex::encode(raw_bytes);
            let mut hasher = Sha256::new();
            hasher.update(raw_token.as_bytes());
            let token_hash = hasher.finalize().to_vec();
            sqlx::query(
                "INSERT INTO user_feed_tokens (user_id, token_hash)
                 VALUES ($1, $2)
                 ON CONFLICT (user_id) DO UPDATE
                 SET token_hash = EXCLUDED.token_hash, created_at = NOW(), last_used_at = NULL",
            )
            .bind(sess.user.id)
            .bind(token_hash)
            .execute(&state.pool)
            .await
            .map_err(bw_db::error::DbError::from)?;
            render_settings_account(
                &state,
                &nonce,
                sess,
                client_ip,
                Some("Private feed token rotated. Save the token below now.".to_string()),
                None,
                Some(raw_token),
            )
            .await
        }
        "revoke_feed_token" => {
            sqlx::query("DELETE FROM user_feed_tokens WHERE user_id = $1")
                .bind(sess.user.id)
                .execute(&state.pool)
                .await
                .map_err(bw_db::error::DbError::from)?;
            render_settings_account(
                &state,
                &nonce,
                sess,
                client_ip,
                Some("Private feed token revoked.".to_string()),
                None,
                None,
            )
            .await
        }
        "update_ip_allowlist" => {
            let (settings, _) = state.load_site_metadata().await?;
            if !settings.feature_ip_allowlist {
                return Err(WebError::NotFound(
                    "Login IP allowlist feature is disabled.".to_string(),
                ));
            }
            let raw = form.allowed_login_cidrs.as_deref().unwrap_or("");
            let parsed = match bw_core::ip_allowlist::parse_allowlist_input(raw) {
                Ok(list) => list,
                Err(msg) => {
                    return render_settings_account(
                        &state,
                        &nonce,
                        sess,
                        client_ip,
                        None,
                        Some(msg),
                        None,
                    )
                    .await;
                }
            };
            if !parsed.is_empty()
                && !bw_core::ip_allowlist::ip_matches_allowlist(client_ip, &parsed)
            {
                return render_settings_account(
                    &state,
                    &nonce,
                    sess,
                    client_ip,
                    None,
                    Some(format!(
                        "Self-lockout protection: your current IP ({client_ip}) must match at least one entry in your allowlist."
                    )),
                    None,
                )
                .await;
            }
            bw_db::v15::IpAllowlistRepo::set_allowed_cidrs(
                &state.pool,
                sess.user.user_id(),
                &parsed,
            )
            .await?;
            let notice = if parsed.is_empty() {
                "Login IP allowlist cleared (logins allowed from any IP).".to_string()
            } else {
                format!("Saved {} allowed login IP/CIDR entries.", parsed.len())
            };
            render_settings_account(&state, &nonce, sess, client_ip, Some(notice), None, None).await
        }
        "disable_2fa" => {
            let uid = sess.user.user_id();
            if AuthRepo::user_requires_2fa(&state.pool, uid).await? {
                return render_settings_account(
                    &state,
                    &nonce,
                    sess,
                    client_ip,
                    None,
                    Some("Your group policy requires two-factor authentication.".to_string()),
                    None,
                )
                .await;
            }
            if let Some(retry) = state.rate_limiter.check_and_record_ip_2fa(client_ip) {
                return Err(WebError::TooManyRequests {
                    retry_after: retry,
                    message: "Too many 2FA verification attempts. Please wait and try again."
                        .to_string(),
                });
            }
            let Some(totp_rec) = AuthRepo::get_user_totp(&state.pool, uid)
                .await?
                .filter(|t| t.enabled)
            else {
                return render_settings_account(
                    &state,
                    &nonce,
                    sess,
                    client_ip,
                    Some("Two-factor authentication is not currently enabled.".to_string()),
                    None,
                    None,
                )
                .await;
            };

            // Step-up re-authentication: verify current password (when enabled) AND a current TOTP/recovery code.
            let scheme = sess.user.scheme();
            if scheme != PasswordScheme::Disabled {
                let cur_pw = form.current_password.as_deref().unwrap_or("");
                if cur_pw.is_empty() {
                    return render_settings_account(
                        &state,
                        &nonce,
                        sess,
                        client_ip,
                        None,
                        Some(
                            "Enter your current password to disable two-factor authentication."
                                .to_string(),
                        ),
                        None,
                    )
                    .await;
                }
                let uname = sess.user.username.clone();
                let stored = sess.user.password_hash.clone();
                let cur_zero = Zeroizing::new(cur_pw.to_string());
                let cfg = state.argon2_config;
                let verified_pw = tokio::task::spawn_blocking(move || {
                    verify_password(&uname, &cur_zero, &stored, scheme, cfg)
                })
                .await
                .map_err(|e| WebError::Internal(e.to_string()))?;
                if !verified_pw.valid {
                    return render_settings_account(
                        &state,
                        &nonce,
                        sess,
                        client_ip,
                        None,
                        Some("Current password is incorrect.".to_string()),
                        None,
                    )
                    .await;
                }
            }

            let submitted_code = form.totp_code.as_deref().map(str::trim).unwrap_or("");
            let (secret, _) = decrypt_totp_secret_with_keyring(
                &state.totp_keyring,
                uid,
                &totp_rec.secret_encrypted,
            )
            .map_err(|e| WebError::Internal(e.to_string()))?;
            let now_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let mut verified_2fa = false;
            if let Some(step) = verify_totp_code(
                &secret,
                submitted_code,
                now_secs,
                totp_rec.last_used_time_step,
            ) {
                verified_2fa = AuthRepo::advance_totp_time_step(&state.pool, uid, step).await?;
            } else {
                let candidates =
                    recovery_code_candidate_hashes(&state.totp_keyring, uid, submitted_code);
                if !candidates.is_empty()
                    && AuthRepo::consume_recovery_code_any(&state.pool, uid, &candidates).await?
                {
                    verified_2fa = true;
                }
            }
            if !verified_2fa {
                return render_settings_account(
                    &state,
                    &nonce,
                    sess,
                    client_ip,
                    None,
                    Some(
                        "Enter a valid 6-digit authenticator code or recovery code to disable 2FA."
                            .to_string(),
                    ),
                    None,
                )
                .await;
            }

            AuthRepo::disable_user_totp(&state.pool, uid).await?;
            let _ = AuditRepo::record(
                &state.pool,
                Some(uid),
                &sess.user.display_name,
                "user.totp_disabled",
                "user",
                Some(uid.0),
                Some(IpNetwork::from(client_ip)),
                serde_json::json!({}),
            )
            .await;

            // Revoke all other sessions and rotate current session cookie after MFA downgrade.
            UserRepo::delete_user_sessions(&state.pool, uid).await?;
            let user_agent = sanitize_user_agent(&headers);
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
            let mut rotated_sess = sess.clone();
            rotated_sess.session_id_hash = minted.session_id_hash;
            rotated_sess.csrf_token = minted.csrf_token;
            let mut res = render_settings_account(
                &state,
                &nonce,
                &rotated_sess,
                client_ip,
                Some("Two-factor authentication disabled and other sessions revoked.".to_string()),
                None,
                None,
            )
            .await?;
            if let Ok(hv) = HeaderValue::from_str(&minted.cookie_header) {
                res.headers_mut().append(header::SET_COOKIE, hv);
            }
            Ok(res)
        }
        "regenerate_recovery_codes" => {
            let uid = sess.user.user_id();
            if let Some(retry) = state.rate_limiter.check_and_record_ip_2fa(client_ip) {
                return Err(WebError::TooManyRequests {
                    retry_after: retry,
                    message: "Too many 2FA verification attempts. Please wait and try again."
                        .to_string(),
                });
            }
            let Some(totp_rec) = AuthRepo::get_user_totp(&state.pool, uid)
                .await?
                .filter(|t| t.enabled)
            else {
                return render_settings_account(
                    &state,
                    &nonce,
                    sess,
                    client_ip,
                    None,
                    Some("Two-factor authentication must be enabled before regenerating recovery codes.".to_string()),
                    None,
                )
                .await;
            };

            let scheme = sess.user.scheme();
            if scheme != PasswordScheme::Disabled {
                let cur_pw = form.current_password.as_deref().unwrap_or("");
                if cur_pw.is_empty() {
                    return render_settings_account(
                        &state,
                        &nonce,
                        sess,
                        client_ip,
                        None,
                        Some(
                            "Enter your current password to regenerate recovery codes.".to_string(),
                        ),
                        None,
                    )
                    .await;
                }
                let uname = sess.user.username.clone();
                let stored = sess.user.password_hash.clone();
                let cur_zero = Zeroizing::new(cur_pw.to_string());
                let cfg = state.argon2_config;
                let verified_pw = tokio::task::spawn_blocking(move || {
                    verify_password(&uname, &cur_zero, &stored, scheme, cfg)
                })
                .await
                .map_err(|e| WebError::Internal(e.to_string()))?;
                if !verified_pw.valid {
                    return render_settings_account(
                        &state,
                        &nonce,
                        sess,
                        client_ip,
                        None,
                        Some("Current password is incorrect.".to_string()),
                        None,
                    )
                    .await;
                }
            }

            let submitted_code = form.totp_code.as_deref().map(str::trim).unwrap_or("");
            let (secret, _) = decrypt_totp_secret_with_keyring(
                &state.totp_keyring,
                uid,
                &totp_rec.secret_encrypted,
            )
            .map_err(|e| WebError::Internal(e.to_string()))?;
            let now_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let verified_totp = if let Some(step) = verify_totp_code(
                &secret,
                submitted_code,
                now_secs,
                totp_rec.last_used_time_step,
            ) {
                AuthRepo::advance_totp_time_step(&state.pool, uid, step).await?
            } else {
                false
            };
            if !verified_totp {
                return render_settings_account(
                    &state,
                    &nonce,
                    sess,
                    client_ip,
                    None,
                    Some(
                        "Enter a valid 6-digit authenticator code to regenerate recovery codes."
                            .to_string(),
                    ),
                    None,
                )
                .await;
            }

            let new_codes = generate_recovery_codes();
            let hashes: Vec<String> = new_codes
                .iter()
                .map(|c| hash_recovery_code_v2(&state.totp_key, uid, c))
                .collect();
            AuthRepo::replace_recovery_codes(&state.pool, uid, &hashes).await?;
            let _ = AuditRepo::record(
                &state.pool,
                Some(uid),
                &sess.user.display_name,
                "user.totp_recovery_regenerated",
                "user",
                Some(uid.0),
                Some(IpNetwork::from(client_ip)),
                serde_json::json!({}),
            )
            .await;
            render_settings_account_with_codes(
                &state,
                &nonce,
                sess,
                client_ip,
                Some("Generated 10 new single-use recovery codes. Your previous codes are no longer valid.".to_string()),
                None,
                None,
                Some(new_codes),
            )
            .await
        }
        _ => Err(WebError::BadRequest("Unknown account action".to_string())),
    }
}

pub async fn settings_profile_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    let fields = ProfileRepo::get_user_field_values(&state.pool, sess.user.user_id()).await?;
    let field_vms: Vec<serde_json::Value> = fields
        .into_iter()
        .filter(|f| {
            f.editable_by == "user"
                || (f.editable_by == "staff" && (sess.identity.is_staff || sess.identity.is_admin))
                || (f.editable_by == "admin" && sess.identity.is_admin)
        })
        .map(|f| {
            serde_json::json!({
                "field_id": f.field_id,
                "name": f.name,
                "description": f.description,
                "field_type": f.field_type,
                "value": f.value,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/settings_profile.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Profile Settings".to_string() },
            "theme": theme,
            "page_title": "Profile Settings",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "unread_badge": ctx.unread_badge,
            "display_name": sess.user.display_name,
            "custom_title": sess.user.custom_title,
            "avatar_url": sess.user.avatar_url.as_deref().unwrap_or(""),
            "signature_raw": sess.user.signature_raw,
            "signature_format": sess.user.signature_format,
            "custom_fields": field_vms,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn settings_profile_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };

    let mut csrf: Option<String> = None;
    let mut display_name = sess.user.display_name.clone();
    let mut custom_title = sess.user.custom_title.clone();
    let mut avatar_url = String::new();
    let mut signature_raw = String::new();
    let mut signature_format = String::from("markdown");
    let mut custom_updates: Vec<(i64, String)> = Vec::new();

    for (k, v) in url::form_urlencoded::parse(&body) {
        match k.as_ref() {
            "_csrf" => csrf = Some(v.into_owned()),
            "display_name" => {
                let s = v.trim();
                if !s.is_empty() {
                    display_name = s.chars().take(64).collect();
                }
            }
            "custom_title" => custom_title = v.trim().chars().take(80).collect(),
            "avatar_url" => avatar_url = v.trim().to_string(),
            "signature_raw" => signature_raw = v.chars().take(2000).collect(),
            "signature_format" => signature_format = v.into_owned(),
            other if other.starts_with("cf_") => {
                if let Ok(fid) = other.trim_start_matches("cf_").parse::<i64>() {
                    custom_updates.push((fid, v.into_owned()));
                }
            }
            _ => {}
        }
    }
    verify_csrf(&state, &headers, sess, csrf.as_deref())?;

    let avatar_clean = if avatar_url.is_empty() {
        None
    } else if avatar_url.starts_with("https://") || avatar_url.starts_with("http://") {
        Some(avatar_url)
    } else {
        return Err(WebError::BadRequest(
            "Avatar URL must begin with https:// or http://".to_string(),
        ));
    };

    let sig_fmt = if signature_format == "smf_bbcode" {
        BodyFormat::SmfBbcode
    } else {
        BodyFormat::Markdown
    };
    let sig_html = {
        let render_ctx = RenderContext {
            base_path: &state.urls.base_path,
            ..RenderContext::default()
        };
        match sig_fmt {
            BodyFormat::Markdown => render_markdown(&signature_raw, &render_ctx).html,
            BodyFormat::SmfBbcode => render_bbcode(&signature_raw, &render_ctx, &[]).html,
        }
    };

    UserRepo::update_profile(
        &state.pool,
        sess.user.user_id(),
        &display_name,
        &custom_title,
        &signature_raw,
        sig_fmt,
        &sig_html,
        sess.user.avatar_attachment_id,
        avatar_clean.as_deref(),
    )
    .await?;

    if !custom_updates.is_empty() {
        ProfileRepo::set_user_field_values(
            &state.pool,
            sess.user.user_id(),
            &custom_updates,
            sess.identity.is_staff,
            sess.identity.is_admin,
        )
        .await?;
    }

    Ok(Redirect::to(&state.urls.url_for("/settings/profile")).into_response())
}

pub async fn settings_preferences_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    let themes_reg = state.themes.load();
    let themes_list: Vec<serde_json::Value> = themes_reg
        .list_themes()
        .into_iter()
        .map(|t| {
            serde_json::json!({
                "id": t.manifest.id,
                "name": t.manifest.name,
                "schemes": t.manifest.color_schemes,
            })
        })
        .collect();

    let ignored_rows: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT u.id, u.username, u.display_name
         FROM user_ignores ui
         JOIN users u ON u.id = ui.ignored_user_id
         WHERE ui.user_id = $1
         ORDER BY u.display_name ASC",
    )
    .bind(sess.user.id)
    .fetch_all(&state.pool)
    .await
    .map_err(bw_db::error::DbError::from)?;
    let ignored_vms: Vec<serde_json::Value> = ignored_rows
        .into_iter()
        .map(|(id, username, display_name)| {
            serde_json::json!({ "id": id, "username": username, "display_name": display_name })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = themes_reg.render(
        &tid,
        "pages/settings_preferences.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Preferences".to_string() },
            "theme": theme,
            "page_title": "Preferences",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "viewer_is_staff": sess.identity.is_staff || sess.identity.is_admin,
            "available_themes": themes_list,
            "allow_user_selection": ctx.settings.theme_allow_user_selection,
            "user_theme_id": sess.user.theme_id.as_deref().unwrap_or(""),
            "user_color_scheme": sess.user.color_scheme.as_deref().unwrap_or(""),
            "timezone": sess.user.timezone,
            "default_post_format": sess.user.default_post_format,
            "composer_mode": sess.user.composer_mode,
            "live_updates_mode": sess.user.live_updates_mode,
            "desktop_notifications": sess.user.desktop_notifications,
            "live_updates_enabled": ctx.settings.live_updates_enabled,
            "live_updates_auto_load": ctx.settings.live_updates_auto_load,
            "live_updates_desktop_notifications": ctx.settings.live_updates_desktop_notifications,
            "feature_visual_composer": ctx.settings.feature_visual_composer,
            "user_posts_per_page": sess.user.posts_per_page.map(|n| n.to_string()).unwrap_or_default(),
            "site_default_posts_per_page": ctx.settings.posts_per_page,
            "hide_signatures": sess.user.hide_signatures,
            "hide_avatars": sess.user.hide_avatars,
            "hide_online": sess.user.hide_online,
            "ignored_users": ignored_vms,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn settings_preferences_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<PreferencesForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    if form.action.as_deref() == Some("unignore")
        && let Some(uid) = form.unignore_user_id
    {
        sqlx::query("DELETE FROM user_ignores WHERE user_id = $1 AND ignored_user_id = $2")
            .bind(sess.user.id)
            .bind(uid)
            .execute(&state.pool)
            .await
            .map_err(bw_db::error::DbError::from)?;
        return Ok(Redirect::to(&state.urls.url_for("/settings/preferences")).into_response());
    }

    let reg = state.themes.load();
    let chosen_theme = form
        .theme_id
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty() && reg.has_theme(t));
    let chosen_scheme = form
        .color_scheme
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let timezone = form
        .timezone
        .as_deref()
        .map(str::trim)
        .filter(|z| !z.is_empty())
        .unwrap_or("UTC");
    let fmt = if form.default_post_format.as_deref() == Some("smf_bbcode") {
        BodyFormat::SmfBbcode
    } else {
        BodyFormat::Markdown
    };
    let composer_mode = if form.composer_mode.as_deref() == Some("source") {
        "source"
    } else if form.composer_mode.is_none() {
        sess.user.composer_mode.as_str()
    } else {
        "visual"
    };
    let live_updates_mode = match form.live_updates_mode.as_deref() {
        Some("off") => "off",
        Some("auto") => "auto",
        Some("banner") => "banner",
        _ => sess.user.live_updates_mode.as_str(),
    };
    let desktop_notifications = if form.desktop_notifications_present.is_some() {
        form.desktop_notifications.is_some()
    } else {
        sess.user.desktop_notifications
    };
    let posts_per_page = form
        .posts_per_page
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<i32>().ok())
        .map(|n| n.clamp(5, 100));
    let hide_sigs = form.hide_signatures.is_some();
    let hide_av = form.hide_avatars.is_some();
    let hide_onl = form.hide_online.is_some();

    UserRepo::update_preferences(
        &state.pool,
        sess.user.user_id(),
        chosen_theme,
        chosen_scheme,
        timezone,
        fmt,
        composer_mode,
        live_updates_mode,
        desktop_notifications,
        posts_per_page,
        hide_sigs,
        hide_av,
        hide_onl,
    )
    .await?;

    // Immediately sync online visibility in `online_presence` and clear throttle cache.
    let _ = sqlx::query("UPDATE online_presence SET is_hidden = $2 WHERE user_id = $1")
        .bind(sess.user.id)
        .bind(hide_onl)
        .execute(&state.pool)
        .await;
    state.clear_presence_throttle(&format!("u:{}", sess.user.id));

    Ok(Redirect::to(&state.urls.url_for("/settings/preferences")).into_response())
}

pub async fn settings_sessions_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    let rows = UserRepo::list_user_sessions(&state.pool, sess.user.user_id()).await?;

    let session_vms: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|s| {
            let is_current = s.id == sess.session_id_hash;
            let tag = session_hmac_id(&state.form_hmac_key, &s.id);
            serde_json::json!({
                "tag": tag,
                "is_current": is_current,
                "user_agent": if s.user_agent.is_empty() { "Browser Session" } else { s.user_agent.as_str() },
                "remember_me": s.remember_me,
                "last_seen_label": fmt_time(s.last_seen_at).1,
                "expires_label": fmt_time(s.expires_at).1,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/settings_sessions.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Active Sessions".to_string() },
            "theme": theme,
            "page_title": "Active Sessions",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "unread_badge": ctx.unread_badge,
            "sessions": session_vms,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn settings_sessions_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<SessionsForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    if form.action == "revoke_all_other" {
        UserRepo::delete_other_sessions(&state.pool, sess.user.user_id(), &sess.session_id_hash)
            .await?;
    } else if form.action == "revoke_one"
        && let Some(tag) = form.session_tag.as_deref()
    {
        let rows = UserRepo::list_user_sessions(&state.pool, sess.user.user_id()).await?;
        for s in rows {
            if session_hmac_id(&state.form_hmac_key, &s.id) == tag && s.id != sess.session_id_hash {
                UserRepo::delete_user_session_by_hash(&state.pool, sess.user.user_id(), &s.id)
                    .await?;
                break;
            }
        }
    }

    Ok(Redirect::to(&state.urls.url_for("/settings/sessions")).into_response())
}
