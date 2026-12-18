//! v1.1 "Beyond Classic Forum" HTTP handlers:
//! - Threadmarks (`POST /topics/{id}/threadmarks`, `POST /topics/{id}/threadmarks/{post_id}/delete`)
//! - Accepted Solutions (`POST /topics/{id}/solution`, `POST /admin/boards/{id}/solutions`)
//! - Per-Topic Slow Mode (`POST /topics/{id}/slow-mode`)
//! - Self-Hosted WebAuthn Passkeys (`POST /auth/passkeys/{register,login}/{start,finish}`, delete)

use axum::Json;
use axum::extract::{Extension, Form, Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use bw_core::types::{AccountStatus, BoardId, PostId, TopicId};
use bw_core::webauthn::{
    COSE_ALG_ES256, COSE_ALG_ES384, COSE_ALG_RS256, b64url_decode, b64url_encode,
    generate_challenge, rp_and_origin_from_public_url, verify_authentication, verify_registration,
};
use bw_db::auth::AuthRepo;
use bw_db::beyond::{PasskeyRepo, SlowModeRepo, SolutionRepo, ThreadmarkRepo};
use bw_db::forum::ForumRepo;
use bw_db::moderation::AuditRepo;
use bw_db::settings::SettingsRepo;
use bw_db::users::UserRepo;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use sqlx::types::ipnetwork::IpNetwork;

use crate::auth_handlers::{MintSessionOptions, mint_session};
use crate::auth_middleware::{
    AuthContext, sanitize_user_agent, verify_csrf, verify_optional_same_origin,
};
use crate::client_ip::ResolvedClientIp;
use crate::error::WebError;
use crate::forum_handlers::{load_viewer_context, resource_path};
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct ThreadmarkForm {
    pub _csrf: Option<String>,
    pub post_id: i64,
    pub label: String,
    pub category: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CsrfForm {
    pub _csrf: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SolutionForm {
    pub _csrf: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub post_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct SlowModeForm {
    pub _csrf: Option<String>,
    pub slow_mode_seconds: i32,
}

#[derive(Debug, Deserialize)]
pub struct BoardSolutionsForm {
    pub _csrf: Option<String>,
    pub enable_solutions: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PasskeyRegisterFinishPayload {
    pub challenge: String,
    pub client_data_json: String,
    pub attestation_object: String,
    pub label: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PasskeyLoginStartPayload {
    pub username: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PasskeyLoginFinishPayload {
    pub challenge: String,
    pub credential_id: String,
    pub client_data_json: String,
    pub authenticator_data: String,
    pub signature: String,
    pub next: Option<String>,
}

/// Add or update a threadmark on a post (allowed for topic OP or board moderators/admins).
pub async fn threadmark_upsert_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(topic_id): Path<i64>,
    Form(form): Form<ThreadmarkForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.settings.feature_threadmarks {
        return Err(WebError::NotFound(
            "Threadmarks feature is disabled.".to_string(),
        ));
    }
    let eval = ctx.evaluator();
    let Some(topic) = ForumRepo::get_topic(&state.pool, TopicId(topic_id)).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    let board_id = BoardId(topic.board_id);
    if !eval.can_board(Some(&sess.identity), "board.view", board_id) {
        return Err(WebError::NotFound("Topic not found".to_string()));
    }

    let is_op = topic.author_id == Some(sess.user.id);
    let is_mod = eval.can_moderate_board(&sess.identity, board_id);
    if !is_op && !is_mod {
        return Err(WebError::Forbidden(
            "Only the topic author or board moderators can add threadmarks.".to_string(),
        ));
    }

    let Some(post) = ForumRepo::get_post(&state.pool, PostId(form.post_id)).await? else {
        return Err(WebError::NotFound("Post not found".to_string()));
    };
    if post.topic_id != topic.id || post.deleted_at.is_some() {
        return Err(WebError::BadRequest(
            "Post does not belong to this topic.".to_string(),
        ));
    }

    ThreadmarkRepo::upsert(
        &state.pool,
        TopicId(topic.id),
        PostId(post.id),
        &form.label,
        form.category.as_deref().unwrap_or("Milestone"),
        sess.user.user_id(),
    )
    .await?;

    let target = state.urls.url_for(&format!(
        "{}#post-{}",
        resource_path("topics", topic.id, &topic.slug),
        post.id
    ));
    Ok(Redirect::to(&target).into_response())
}

/// Remove a threadmark from a post (OP or moderator).
pub async fn threadmark_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path((topic_id, post_id)): Path<(i64, i64)>,
    Form(form): Form<CsrfForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.settings.feature_threadmarks {
        return Err(WebError::NotFound(
            "Threadmarks feature is disabled.".to_string(),
        ));
    }
    let eval = ctx.evaluator();
    let Some(topic) = ForumRepo::get_topic(&state.pool, TopicId(topic_id)).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    let is_op = topic.author_id == Some(sess.user.id);
    let is_mod = eval.can_moderate_board(&sess.identity, BoardId(topic.board_id));
    if !is_op && !is_mod {
        return Err(WebError::Forbidden(
            "Not authorized to remove threadmarks.".to_string(),
        ));
    }

    ThreadmarkRepo::delete_for_post(&state.pool, TopicId(topic.id), PostId(post_id)).await?;
    let target = state
        .urls
        .url_for(&resource_path("topics", topic.id, &topic.slug));
    Ok(Redirect::to(&target).into_response())
}

/// Mark or clear the accepted solution post on a topic (when board has `enable_solutions = true`).
pub async fn topic_solution_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(topic_id): Path<i64>,
    Form(form): Form<SolutionForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.settings.feature_solutions {
        return Err(WebError::NotFound(
            "Accepted Solutions feature is disabled.".to_string(),
        ));
    }
    let eval = ctx.evaluator();
    let Some(topic) = ForumRepo::get_topic(&state.pool, TopicId(topic_id)).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    let board_id = BoardId(topic.board_id);
    if !eval.can_board(Some(&sess.identity), "board.view", board_id) {
        return Err(WebError::NotFound("Topic not found".to_string()));
    }
    if !SolutionRepo::board_solutions_enabled(&state.pool, board_id).await? {
        return Err(WebError::Forbidden(
            "Accepted solutions are not enabled for this board.".to_string(),
        ));
    }

    let is_op = topic.author_id == Some(sess.user.id);
    let is_mod = eval.can_moderate_board(&sess.identity, board_id);
    if !is_op && !is_mod {
        return Err(WebError::Forbidden(
            "Only the topic starter or moderators can mark a solution.".to_string(),
        ));
    }

    let pid = form.post_id.filter(|&id| id > 0).map(PostId);
    SolutionRepo::set_topic_solution(&state.pool, TopicId(topic.id), pid).await?;

    let target = state
        .urls
        .url_for(&resource_path("topics", topic.id, &topic.slug));
    Ok(Redirect::to(&target).into_response())
}

/// Admin toggle for per-board Accepted Solution (Q&A / Solved) mode.
pub async fn admin_board_solutions_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(board_id): Path<i64>,
    Form(form): Form<BoardSolutionsForm>,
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

    let enabled = matches!(
        form.enable_solutions.as_deref(),
        Some("1" | "true" | "on" | "yes")
    );
    SolutionRepo::set_board_solutions_enabled(&state.pool, BoardId(board_id), enabled).await?;
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.board.solutions",
        "board",
        Some(board_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "enable_solutions": enabled }),
    )
    .await?;

    Ok(Redirect::to(&state.urls.url_for("/admin/boards")).into_response())
}

/// Moderator action to configure per-topic slow mode (seconds between replies per member; 0 = off).
pub async fn topic_slow_mode_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(topic_id): Path<i64>,
    Form(form): Form<SlowModeForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let Some(topic) = ForumRepo::get_topic(&state.pool, TopicId(topic_id)).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    if !eval.can_moderate_board(&sess.identity, BoardId(topic.board_id)) {
        return Err(WebError::Forbidden(
            "Moderator permission required to change slow mode.".to_string(),
        ));
    }

    let clamped = form.slow_mode_seconds.clamp(0, 86_400);
    SlowModeRepo::set_topic_slow_mode(&state.pool, TopicId(topic.id), clamped).await?;
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "mod.topic.slow_mode",
        "topic",
        Some(topic.id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "slow_mode_seconds": clamped }),
    )
    .await?;

    let target = state
        .urls
        .url_for(&resource_path("topics", topic.id, &topic.slug));
    Ok(Redirect::to(&target).into_response())
}

/// Starts WebAuthn passkey registration for the logged-in user (returns creation options JSON).
pub async fn passkey_register_start_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, None)?;

    let (rp_id, _origin) = rp_and_origin_from_public_url(&state.urls.public_url)
        .map_err(|e| WebError::Internal(e.to_string()))?;
    let settings = SettingsRepo::load_all(&state.pool).await?;
    let (challenge_raw, challenge_hash) = generate_challenge();
    PasskeyRepo::store_challenge(
        &state.pool,
        &challenge_hash,
        "register",
        Some(sess.user.user_id()),
        300,
    )
    .await?;

    let existing = PasskeyRepo::list_for_user(&state.pool, sess.user.user_id()).await?;
    let exclude: Vec<serde_json::Value> = existing
        .iter()
        .map(|k| {
            serde_json::json!({
                "type": "public-key",
                "id": b64url_encode(&k.credential_id),
            })
        })
        .collect();

    Ok(Json(serde_json::json!({
        "challenge": b64url_encode(&challenge_raw),
        "rp": { "id": rp_id, "name": settings.site_name },
        "user": {
            "id": b64url_encode(&sess.user.id.to_be_bytes()),
            "name": sess.user.username,
            "displayName": sess.user.display_name,
        },
        "pubKeyCredParams": [
            { "type": "public-key", "alg": COSE_ALG_ES384 },
            { "type": "public-key", "alg": COSE_ALG_ES256 },
            { "type": "public-key", "alg": COSE_ALG_RS256 }
        ],
        "timeout": 60000,
        "attestation": "none",
        "excludeCredentials": exclude,
        "authenticatorSelection": {
            "residentKey": "preferred",
            "userVerification": "preferred"
        }
    })))
}

/// Finishes WebAuthn passkey registration, cryptographically verifying `attestationObject`.
pub async fn passkey_register_finish_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Json(payload): Json<PasskeyRegisterFinishPayload>,
) -> Result<Json<serde_json::Value>, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, None)?;

    let challenge_raw =
        b64url_decode(&payload.challenge).map_err(|e| WebError::BadRequest(e.to_string()))?;
    let challenge_hash = Sha256::digest(&challenge_raw).to_vec();
    let Some(ch) = PasskeyRepo::consume_challenge(&state.pool, &challenge_hash, "register").await?
    else {
        return Err(WebError::BadRequest(
            "Passkey challenge expired or already used.".to_string(),
        ));
    };
    if ch.user_id != Some(sess.user.id) {
        return Err(WebError::Forbidden(
            "Challenge does not match current user.".to_string(),
        ));
    }

    let client_data_json = b64url_decode(&payload.client_data_json)
        .map_err(|e| WebError::BadRequest(e.to_string()))?;
    let attestation_object = b64url_decode(&payload.attestation_object)
        .map_err(|e| WebError::BadRequest(e.to_string()))?;
    let (rp_id, origin) = rp_and_origin_from_public_url(&state.urls.public_url)
        .map_err(|e| WebError::Internal(e.to_string()))?;

    let verified = verify_registration(
        &client_data_json,
        &attestation_object,
        &challenge_raw,
        &rp_id,
        &origin,
    )
    .map_err(|e| WebError::BadRequest(e.to_string()))?;

    let rec = PasskeyRepo::create_passkey(
        &state.pool,
        sess.user.user_id(),
        &verified.credential_id,
        &verified.public_key_cose,
        verified.algorithm,
        verified.sign_count,
        payload.label.as_deref().unwrap_or("Passkey"),
    )
    .await?;

    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "auth.passkey.registered",
        "user",
        Some(sess.user.id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "passkey_id": rec.id, "algorithm": rec.algorithm }),
    )
    .await?;

    Ok(Json(serde_json::json!({
        "ok": true,
        "id": rec.id,
        "label": rec.label,
    })))
}

/// Revokes one of the logged-in user's passkeys.
pub async fn passkey_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(passkey_id): Path<i64>,
    Form(form): Form<CsrfForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    PasskeyRepo::delete_for_user(&state.pool, sess.user.user_id(), passkey_id).await?;
    Ok(Redirect::to(&state.urls.url_for("/settings/account")).into_response())
}

/// Starts passwordless WebAuthn passkey authentication (public endpoint).
pub async fn passkey_login_start_post(
    State(state): State<AppState>,
    Json(payload): Json<PasskeyLoginStartPayload>,
) -> Result<Json<serde_json::Value>, WebError> {
    let (rp_id, _origin) = rp_and_origin_from_public_url(&state.urls.public_url)
        .map_err(|e| WebError::Internal(e.to_string()))?;

    let mut allow_credentials = Vec::new();
    let mut target_uid = None;
    if let Some(ref uname) = payload.username
        && !uname.trim().is_empty()
        && let Some(user) = UserRepo::find_by_username_ci(&state.pool, uname.trim()).await?
    {
        target_uid = Some(user.user_id());
        let keys = PasskeyRepo::list_for_user(&state.pool, user.user_id()).await?;
        for k in keys {
            allow_credentials.push(serde_json::json!({
                "type": "public-key",
                "id": b64url_encode(&k.credential_id),
            }));
        }
    }

    let (challenge_raw, challenge_hash) = generate_challenge();
    PasskeyRepo::store_challenge(&state.pool, &challenge_hash, "login", target_uid, 300).await?;

    Ok(Json(serde_json::json!({
        "challenge": b64url_encode(&challenge_raw),
        "rpId": rp_id,
        "timeout": 60000,
        "userVerification": "preferred",
        "allowCredentials": allow_credentials,
    })))
}

/// Finishes WebAuthn passkey login, verifying signature + sign_count, and sets the session cookie.
pub async fn passkey_login_finish_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Json(payload): Json<PasskeyLoginFinishPayload>,
) -> Result<Response, WebError> {
    verify_optional_same_origin(&state, &headers)?;
    let challenge_raw =
        b64url_decode(&payload.challenge).map_err(|e| WebError::BadRequest(e.to_string()))?;
    let challenge_hash = Sha256::digest(&challenge_raw).to_vec();
    if PasskeyRepo::consume_challenge(&state.pool, &challenge_hash, "login")
        .await?
        .is_none()
    {
        return Err(WebError::Unauthorized(
            "Passkey login challenge expired or already used.".to_string(),
        ));
    }

    let cred_id =
        b64url_decode(&payload.credential_id).map_err(|e| WebError::BadRequest(e.to_string()))?;
    let Some(passkey) = PasskeyRepo::find_by_credential_id(&state.pool, &cred_id).await? else {
        return Err(WebError::Unauthorized(
            "Unknown passkey credential.".to_string(),
        ));
    };

    let client_data_json = b64url_decode(&payload.client_data_json)
        .map_err(|e| WebError::BadRequest(e.to_string()))?;
    let authenticator_data = b64url_decode(&payload.authenticator_data)
        .map_err(|e| WebError::BadRequest(e.to_string()))?;
    let signature =
        b64url_decode(&payload.signature).map_err(|e| WebError::BadRequest(e.to_string()))?;

    let (rp_id, origin) = rp_and_origin_from_public_url(&state.urls.public_url)
        .map_err(|e| WebError::Internal(e.to_string()))?;

    let stored_sc = u32::try_from(passkey.sign_count).unwrap_or(0);
    let verified = verify_authentication(
        &client_data_json,
        &authenticator_data,
        &signature,
        &passkey.public_key_cose,
        stored_sc,
        &challenge_raw,
        &rp_id,
        &origin,
    )
    .map_err(|e| WebError::Unauthorized(e.to_string()))?;

    let Some(user) =
        UserRepo::find_by_id(&state.pool, bw_core::types::UserId(passkey.user_id)).await?
    else {
        return Err(WebError::Unauthorized("Account not found.".to_string()));
    };
    if user.account_status() != AccountStatus::Active {
        return Err(WebError::Forbidden("Account is not active.".to_string()));
    }
    if AuthRepo::find_active_ban(
        &state.pool,
        Some(user.user_id()),
        Some(&user.email),
        Some(client_ip),
        &["full"],
    )
    .await?
    .is_some()
    {
        return Err(WebError::Forbidden(
            "This account is currently suspended.".to_string(),
        ));
    }

    let allowed_cidrs =
        bw_db::v15::IpAllowlistRepo::get_allowed_cidrs(&state.pool, user.user_id()).await?;
    if !bw_core::ip_allowlist::ip_matches_allowlist(client_ip, &allowed_cidrs) {
        let _ = AuditRepo::record(
            &state.pool,
            Some(user.user_id()),
            &user.display_name,
            "auth.passkey.ip_blocked",
            "user",
            Some(user.id),
            Some(IpNetwork::from(client_ip)),
            serde_json::json!({ "client_ip": client_ip.to_string() }),
        )
        .await;
        return Err(WebError::Forbidden(
            "Sign-in from this IP address is not permitted by your account IP allowlist."
                .to_string(),
        ));
    }

    PasskeyRepo::update_sign_count(&state.pool, passkey.id, verified.new_sign_count).await?;

    if let Some(ref existing) = auth.session {
        let _ = UserRepo::delete_session(&state.pool, &existing.session_id_hash).await;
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

    AuditRepo::record(
        &state.pool,
        Some(user.user_id()),
        &user.display_name,
        "auth.passkey.login",
        "user",
        Some(user.id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "passkey_id": passkey.id }),
    )
    .await?;

    let redirect_to = payload
        .next
        .as_deref()
        .filter(|n| state.urls.is_safe_next_url(n))
        .map_or_else(|| state.urls.url_for("/"), ToOwned::to_owned);

    let mut resp = (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "redirect": redirect_to })),
    )
        .into_response();
    if let Ok(hv) = HeaderValue::from_str(&minted.cookie_header) {
        resp.headers_mut().append(header::SET_COOKIE, hv);
    }
    Ok(resp)
}
