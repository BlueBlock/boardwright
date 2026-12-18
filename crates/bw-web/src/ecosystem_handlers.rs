//! Phase 6 (`v1.2`) Ecosystem handlers:
//! 1. Post-quantum signed Community Center static plugin registry (`/admin/plugins/registry/*`)
//! 2. Opt-in ActivityPub Federation Bridge (`/.well-known/webfinger`, `/.well-known/nodeinfo`,
//!    `/federation/nodeinfo/2.1`, `/federation/actor`, `/federation/boards/{id}`,
//!    `/federation/boards/{id}/{outbox,followers,inbox}`, `/federation/posts/{id}`).

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Extension, Form, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use base64::Engine as _;
use bw_bbcode::sanitize::sanitize_html;
use bw_core::rbac::PermissionEvaluator;
use bw_core::ssrf::is_publicly_routable_ip;
use bw_core::types::{BoardId, PostId, TopicId};
use bw_db::federation::{ApActorKeyRecord, FederationRepo};
use bw_db::forum::ForumRepo;
use bw_db::jobs::JobsRepo;
use bw_db::moderation::AuditRepo;
use bw_db::settings::{RegistrationMode, SettingsRepo};
use bw_db::tags::TagRepo;
use bw_plugins::registry::{
    RegistryIndex, verify_and_install_registry_bwp, verify_registry_envelope,
};
use bw_plugins::wasm::{SignaturePolicy, generate_mldsa87_keypair, mldsa87_public_key_hex};
use chrono::Utc;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair as _};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use sqlx::types::ipnetwork::IpNetwork;

use crate::auth_middleware::{AuthContext, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::error::WebError;
use crate::forum_handlers::{
    SiteChrome, fmt_time, load_viewer_context, resolve_page_theme, resource_path,
};
use crate::security_headers::CspNonce;
use crate::state::AppState;

const ACTIVITY_JSON_CT: &str = "application/activity+json; charset=utf-8";
const JRD_JSON_CT: &str = "application/jrd+json; charset=utf-8";

#[derive(Debug, Deserialize)]
pub struct RegistryConfigForm {
    pub _csrf: Option<String>,
    pub registry_url: String,
    pub trusted_keys: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RegistryInstallForm {
    pub _csrf: Option<String>,
    pub plugin_id: String,
}

#[derive(Debug, Deserialize)]
pub struct WebFingerQuery {
    pub resource: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DomainBlockForm {
    pub _csrf: Option<String>,
    pub domain: String,
    pub policy: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DomainUnblockForm {
    pub _csrf: Option<String>,
    pub domain: String,
}

#[derive(Debug, Deserialize)]
pub struct TopicTagsForm {
    pub _csrf: Option<String>,
    pub tags: String,
}

#[derive(Debug, Deserialize)]
pub struct UserSuggestQuery {
    pub q: Option<String>,
}

// ---------------------------------------------------------------------------
// 1. PQ-Signed Community Center Static Plugin Registry
// ---------------------------------------------------------------------------

pub struct RegistryPreview {
    pub registry_url: String,
    pub trusted_keys_text: String,
    pub index: Option<RegistryIndex>,
    pub verified_algorithms: Vec<String>,
    pub error: Option<String>,
}

pub async fn load_registry_preview(state: &AppState) -> RegistryPreview {
    let registry_url = SettingsRepo::get_raw(&state.pool, "plugins.registry_url")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_str().map(ToOwned::to_owned))
        .unwrap_or_default();
    let mut keys: Vec<String> = SettingsRepo::get_raw(&state.pool, "plugins.registry_trusted_keys")
        .await
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
        .unwrap_or_default();
    let trusted_keys_text = keys.join("\n");
    for cfg_key in &state.config.plugins.trusted_signing_keys {
        if !keys.contains(cfg_key) {
            keys.push(cfg_key.clone());
        }
    }

    if registry_url.trim().is_empty() {
        return RegistryPreview {
            registry_url,
            trusted_keys_text,
            index: None,
            verified_algorithms: Vec::new(),
            error: None,
        };
    }

    match fetch_registry_bytes(registry_url.trim()).await {
        Ok(raw) => match std::str::from_utf8(&raw) {
            Ok(text) => match verify_registry_envelope(text, &keys, SignaturePolicy::AnyPqc) {
                Ok(verified) => RegistryPreview {
                    registry_url,
                    trusted_keys_text,
                    index: Some(verified.index),
                    verified_algorithms: verified.verified_algorithms,
                    error: None,
                },
                Err(e) => RegistryPreview {
                    registry_url,
                    trusted_keys_text,
                    index: None,
                    verified_algorithms: Vec::new(),
                    error: Some(format!("Registry signature verification failed: {e}")),
                },
            },
            Err(_) => RegistryPreview {
                registry_url,
                trusted_keys_text,
                index: None,
                verified_algorithms: Vec::new(),
                error: Some("Registry index is not valid UTF-8".to_string()),
            },
        },
        Err(e) => RegistryPreview {
            registry_url,
            trusted_keys_text,
            index: None,
            verified_algorithms: Vec::new(),
            error: Some(format!("Could not fetch registry: {e}")),
        },
    }
}

/// Saves the Community Registry URL & pinned post-quantum trust keys.
pub async fn admin_registry_config_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<RegistryConfigForm>,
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

    let url_clean = form.registry_url.trim().to_string();
    let keys: Vec<String> = form
        .trusted_keys
        .as_deref()
        .unwrap_or("")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect();

    SettingsRepo::set_raw(
        &state.pool,
        "plugins.registry_url",
        serde_json::json!(url_clean),
        Some(sess.user.user_id()),
    )
    .await?;
    SettingsRepo::set_raw(
        &state.pool,
        "plugins.registry_trusted_keys",
        serde_json::json!(keys),
        Some(sess.user.user_id()),
    )
    .await?;

    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.plugin_registry.config",
        "plugin_registry",
        None,
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "registry_url": url_clean, "key_count": keys.len() }),
    )
    .await?;

    Ok(Redirect::to(&state.urls.url_for("/admin/plugins")).into_response())
}

/// Verifies the PQ-signed registry index, downloads the `.bwp` package, verifies its SHA-512,
/// SHA-256, and `.bwp` PQ signatures, and installs it into `plugins_dir` (disabled until approved).
pub async fn admin_registry_install_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<RegistryInstallForm>,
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

    let preview = load_registry_preview(&state).await;
    if let Some(err) = preview.error {
        return Err(WebError::BadRequest(err));
    }
    let Some(index) = preview.index else {
        return Err(WebError::BadRequest(
            "No signed plugin registry is configured.".to_string(),
        ));
    };
    let Some(entry) = index.plugins.iter().find(|p| p.id == form.plugin_id.trim()) else {
        return Err(WebError::NotFound(
            "Plugin not found in signed registry.".to_string(),
        ));
    };

    let bwp_bytes = fetch_registry_bundle(&preview.registry_url, &entry.download_url)
        .await
        .map_err(WebError::BadRequest)?;

    let mut trusted_keys: Vec<String> = preview
        .trusted_keys_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    for k in &state.config.plugins.trusted_signing_keys {
        if !trusted_keys.contains(k) {
            trusted_keys.push(k.clone());
        }
    }

    let installed = verify_and_install_registry_bwp(
        entry,
        &bwp_bytes,
        &state.config.plugins.plugins_dir,
        None,
        &trusted_keys,
        state.config.plugins.allow_unsigned,
        SignaturePolicy::AnyPqc,
    )
    .map_err(|e| WebError::BadRequest(format!("Plugin installation rejected: {e}")))?;

    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.plugin_registry.install",
        "plugin",
        None,
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({
            "plugin_id": installed.manifest.id,
            "version": installed.manifest.version,
            "verified_algorithms": installed.verified_algorithms,
        }),
    )
    .await?;

    Ok(Redirect::to(&state.urls.url_for("/admin/plugins")).into_response())
}

async fn validate_outbound_url(parsed: &url::Url) -> Result<(), String> {
    if !matches!(parsed.scheme(), "https" | "http") {
        return Err("only http/https URLs are permitted".to_string());
    }
    let Some(host) = parsed.host_str() else {
        return Err("URL missing host".to_string());
    };
    let port = parsed.port_or_known_default().unwrap_or(443);
    let addrs = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("DNS resolution failed: {e}"))?;
    let mut saw_any = false;
    for sa in addrs {
        saw_any = true;
        if !is_publicly_routable_ip(sa.ip()) {
            return Err(format!("non-public IP blocked: {}", sa.ip()));
        }
    }
    if !saw_any {
        return Err("DNS returned no addresses".to_string());
    }
    Ok(())
}

async fn fetch_registry_bytes(url: &str) -> Result<Vec<u8>, String> {
    if let Some(local_path) = parse_file_url(url) {
        return tokio::fs::read(&local_path)
            .await
            .map_err(|e| format!("read local registry '{}': {e}", local_path.display()));
    }
    let parsed = url::Url::parse(url).map_err(|e| format!("invalid registry URL: {e}"))?;
    validate_outbound_url(&parsed)
        .await
        .map_err(|e| format!("SSRF blocked registry URL: {e}"))?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client.get(parsed).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > 2 * 1024 * 1024 {
        return Err("registry index exceeds 2 MiB limit".to_string());
    }
    Ok(bytes.to_vec())
}

async fn fetch_registry_bundle(registry_url: &str, download_url: &str) -> Result<Vec<u8>, String> {
    if let Some(reg_path) = parse_file_url(registry_url) {
        let bwp_path = if let Some(abs) = parse_file_url(download_url) {
            abs
        } else if !download_url.contains("://") && !download_url.contains("..") {
            reg_path
                .parent()
                .map_or_else(|| PathBuf::from(download_url), |p| p.join(download_url))
        } else {
            return Err("invalid local bundle path".to_string());
        };
        let bytes = tokio::fs::read(&bwp_path)
            .await
            .map_err(|e| format!("read local bundle '{}': {e}", bwp_path.display()))?;
        if bytes.len() > 16 * 1024 * 1024 {
            return Err("plugin bundle exceeds 16 MiB limit".to_string());
        }
        return Ok(bytes);
    }

    let parsed = url::Url::parse(download_url).map_err(|e| format!("invalid bundle URL: {e}"))?;
    validate_outbound_url(&parsed)
        .await
        .map_err(|e| format!("SSRF blocked bundle URL: {e}"))?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client.get(parsed).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > 16 * 1024 * 1024 {
        return Err("plugin bundle exceeds 16 MiB limit".to_string());
    }
    Ok(bytes.to_vec())
}

fn parse_file_url(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("file://") {
        let clean = if cfg!(windows) {
            rest.strip_prefix('/').unwrap_or(rest)
        } else {
            rest
        };
        return Some(PathBuf::from(clean));
    }
    None
}

// ---------------------------------------------------------------------------
// 2. Opt-In ActivityPub Federation Bridge
// ---------------------------------------------------------------------------

async fn require_federation_enabled(state: &AppState) -> Result<(), WebError> {
    if !state.allow_guest_access.load(Ordering::Relaxed) {
        return Err(WebError::NotFound(
            "Federation is disabled in Private Forum Mode".to_string(),
        ));
    }
    if !FederationRepo::is_enabled(&state.pool).await? {
        return Err(WebError::NotFound("Federation is not enabled".to_string()));
    }
    Ok(())
}

async fn is_board_guest_public(state: &AppState, board_id: BoardId) -> Result<bool, WebError> {
    if !state.allow_guest_access.load(Ordering::Relaxed) {
        return Ok(false);
    }
    let (_, mut snap) = state.load_site_metadata().await?;
    snap.allow_guest_access = true;
    let eval = PermissionEvaluator::new(&snap);
    Ok(eval.can_board(None, "board.view", board_id))
}

fn site_host(state: &AppState) -> String {
    url::Url::parse(&state.urls.public_url)
        .ok()
        .and_then(|u| u.host_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "localhost".to_string())
}

fn abs_url(state: &AppState, path: &str) -> String {
    format!(
        "{}{}",
        state.urls.public_url.trim_end_matches('/'),
        state.urls.url_for(path)
    )
}

/// Generates (or loads) an ECDSA P-256 + ML-DSA-87 actor keypair, encrypting the PKCS#8
/// private key at rest using Boardwright's `v2:` Dual-AEAD Cascade keyring.
async fn ensure_actor_key(state: &AppState, actor_key: &str) -> Result<ApActorKeyRecord, WebError> {
    if let Some(existing) = FederationRepo::get_actor_key(&state.pool, actor_key).await? {
        return Ok(existing);
    }
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
        .map_err(|_| WebError::Internal("P-256 keygen failed".to_string()))?;
    let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
        .map_err(|_| WebError::Internal("P-256 key parse failed".to_string()))?;

    // Wrap uncompressed P-256 public key point (65 bytes) in ASN.1 SubjectPublicKeyInfo DER
    let pub_bytes = kp.public_key().as_ref();
    let mut spki_der = Vec::with_capacity(26 + pub_bytes.len());
    // SEQUENCE (len 89 = 0x59) {
    //   SEQUENCE (len 19 = 0x13) { OID 1.2.840.10045.2.1 (id-ecPublicKey), OID 1.2.840.10045.3.1.7 (prime256v1) }
    //   BIT STRING (len 66 = 0x42, unused bits 0x00) <65-byte uncompressed point>
    // }
    spki_der.extend_from_slice(&[
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01, 0x06, 0x08,
        0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
    ]);
    spki_der.extend_from_slice(pub_bytes);
    let spki_b64 = base64::engine::general_purpose::STANDARD.encode(&spki_der);
    let spki_pem = format!("-----BEGIN PUBLIC KEY-----\n{spki_b64}\n-----END PUBLIC KEY-----\n");

    let (ml_pk, _) = generate_mldsa87_keypair()
        .map_err(|e| WebError::Internal(format!("ML-DSA-87 keygen failed: {e}")))?;
    let mldsa_hex = mldsa87_public_key_hex(&ml_pk);

    let enc_blob = state
        .webhook_keyring
        .encrypt(actor_key.as_bytes(), pkcs8.as_ref())
        .map_err(|e| WebError::Internal(format!("encrypt actor key: {e}")))?;
    let encrypted = base64::engine::general_purpose::STANDARD.encode(enc_blob);

    let rec =
        FederationRepo::upsert_actor_key(&state.pool, actor_key, &spki_pem, &encrypted, &mldsa_hex)
            .await?;
    Ok(rec)
}

fn json_with_ct(ct: &'static str, value: serde_json::Value) -> Response {
    let body = serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string());
    let mut resp = (StatusCode::OK, body).into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
    resp
}

/// `GET /.well-known/webfinger?resource=acct:<handle>@<host>`
pub async fn webfinger_get(
    State(state): State<AppState>,
    Query(q): Query<WebFingerQuery>,
) -> Result<Response, WebError> {
    require_federation_enabled(&state).await?;
    let Some(resource) = q.resource.as_deref().map(str::trim) else {
        return Err(WebError::BadRequest(
            "Missing resource query parameter".to_string(),
        ));
    };
    let host = site_host(&state);
    let Some(acct) = resource.strip_prefix("acct:") else {
        return Err(WebError::NotFound(
            "Unsupported resource scheme".to_string(),
        ));
    };
    let Some((handle, domain)) = acct.split_once('@') else {
        return Err(WebError::NotFound("Invalid acct resource".to_string()));
    };
    if !domain.eq_ignore_ascii_case(&host) {
        return Err(WebError::NotFound("Unknown domain".to_string()));
    }

    if handle.eq_ignore_ascii_case("forum") {
        let actor_url = abs_url(&state, "/federation/actor");
        return Ok(json_with_ct(
            JRD_JSON_CT,
            serde_json::json!({
                "subject": format!("acct:forum@{host}"),
                "links": [
                    {
                        "rel": "self",
                        "type": "application/activity+json",
                        "href": actor_url,
                    }
                ]
            }),
        ));
    }

    let (_, boards) = ForumRepo::list_categories_and_boards(&state.pool).await?;
    let matched_board = boards.into_iter().find(|b| {
        b.slug.eq_ignore_ascii_case(handle)
            || format!("board-{}", b.id).eq_ignore_ascii_case(handle)
    });
    let Some(board) = matched_board else {
        return Err(WebError::NotFound("Actor not found".to_string()));
    };
    if !is_board_guest_public(&state, BoardId(board.id)).await? {
        return Err(WebError::NotFound("Actor not found".to_string()));
    }

    let actor_url = abs_url(&state, &format!("/federation/boards/{}", board.id));
    let page_url = abs_url(&state, &resource_path("boards", board.id, &board.slug));
    Ok(json_with_ct(
        JRD_JSON_CT,
        serde_json::json!({
            "subject": format!("acct:{}@{host}", board.slug),
            "aliases": [page_url],
            "links": [
                {
                    "rel": "self",
                    "type": "application/activity+json",
                    "href": actor_url,
                },
                {
                    "rel": "http://webfinger.net/rel/profile-page",
                    "type": "text/html",
                    "href": page_url,
                }
            ]
        }),
    ))
}

/// `GET /.well-known/nodeinfo`
pub async fn nodeinfo_well_known_get(State(state): State<AppState>) -> Result<Response, WebError> {
    require_federation_enabled(&state).await?;
    Ok(json_with_ct(
        "application/json; charset=utf-8",
        serde_json::json!({
            "links": [
                {
                    "rel": "http://nodeinfo.diaspora.software/ns/schema/2.1",
                    "href": abs_url(&state, "/federation/nodeinfo/2.1"),
                }
            ]
        }),
    ))
}

/// `GET /federation/nodeinfo/2.1`
pub async fn nodeinfo_v21_get(State(state): State<AppState>) -> Result<Response, WebError> {
    require_federation_enabled(&state).await?;
    let (settings, _) = state.load_site_metadata().await?;
    let total_users: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::bigint FROM users WHERE status = 'active'")
            .fetch_one(&state.pool)
            .await
            .map_err(bw_db::error::DbError::from)?;
    let total_posts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint FROM posts WHERE is_approved = TRUE AND deleted_at IS NULL",
    )
    .fetch_one(&state.pool)
    .await
    .map_err(bw_db::error::DbError::from)?;

    Ok(json_with_ct(
        "application/json; profile=\"http://nodeinfo.diaspora.software/ns/schema/2.1#\"",
        serde_json::json!({
            "version": "2.1",
            "software": {
                "name": "boardwright",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "protocols": ["activitypub"],
            "openRegistrations": settings.registration_mode == RegistrationMode::Open,
            "usage": {
                "users": { "total": total_users },
                "localPosts": total_posts,
            },
            "metadata": {
                "nodeName": settings.site_name,
            }
        }),
    ))
}

/// `GET /federation/actor` — Site-wide ActivityPub `Application` actor.
pub async fn federation_site_actor_get(
    State(state): State<AppState>,
) -> Result<Response, WebError> {
    require_federation_enabled(&state).await?;
    let (settings, _) = state.load_site_metadata().await?;
    let key = ensure_actor_key(&state, "site").await?;
    let id = abs_url(&state, "/federation/actor");
    Ok(json_with_ct(
        ACTIVITY_JSON_CT,
        serde_json::json!({
            "@context": [
                "https://www.w3.org/ns/activitystreams",
                "https://w3id.org/security/v1"
            ],
            "id": id,
            "type": "Application",
            "preferredUsername": "forum",
            "name": settings.site_name,
            "url": abs_url(&state, "/"),
            "inbox": abs_url(&state, "/federation/inbox"),
            "outbox": abs_url(&state, "/federation/actor"),
            "publicKey": {
                "id": format!("{id}#main-key"),
                "owner": id,
                "publicKeyPem": key.spki_pem,
            },
            "assertionMethod": [
                {
                    "id": format!("{id}#pq-mldsa87"),
                    "type": "Fips204MlDsa87VerificationKey",
                    "controller": id,
                    "publicKeyMultibase": key.mldsa87_public_key_hex,
                }
            ]
        }),
    ))
}

/// `GET /federation/boards/{id}` — Per-board ActivityPub `Group` actor (strictly guest-public boards only).
pub async fn federation_board_actor_get(
    State(state): State<AppState>,
    Path(board_id): Path<i64>,
) -> Result<Response, WebError> {
    require_federation_enabled(&state).await?;
    let bid = BoardId(board_id);
    if !is_board_guest_public(&state, bid).await? {
        return Err(WebError::NotFound("Board actor not found".to_string()));
    }
    let Some(board) = ForumRepo::get_board(&state.pool, bid).await? else {
        return Err(WebError::NotFound("Board not found".to_string()));
    };
    let key = ensure_actor_key(&state, &format!("board:{board_id}")).await?;
    let id = abs_url(&state, &format!("/federation/boards/{board_id}"));
    Ok(json_with_ct(
        ACTIVITY_JSON_CT,
        serde_json::json!({
            "@context": [
                "https://www.w3.org/ns/activitystreams",
                "https://w3id.org/security/v1"
            ],
            "id": id,
            "type": "Group",
            "preferredUsername": board.slug,
            "name": board.name,
            "summary": board.description,
            "url": abs_url(&state, &resource_path("boards", board.id, &board.slug)),
            "inbox": abs_url(&state, &format!("/federation/boards/{board_id}/inbox")),
            "outbox": abs_url(&state, &format!("/federation/boards/{board_id}/outbox")),
            "followers": abs_url(&state, &format!("/federation/boards/{board_id}/followers")),
            "publicKey": {
                "id": format!("{id}#main-key"),
                "owner": id,
                "publicKeyPem": key.spki_pem,
            },
            "assertionMethod": [
                {
                    "id": format!("{id}#pq-mldsa87"),
                    "type": "Fips204MlDsa87VerificationKey",
                    "controller": id,
                    "publicKeyMultibase": key.mldsa87_public_key_hex,
                }
            ]
        }),
    ))
}

/// `GET /federation/boards/{id}/outbox` — `OrderedCollection` of public `Create(Note)` activities.
pub async fn federation_board_outbox_get(
    State(state): State<AppState>,
    Path(board_id): Path<i64>,
) -> Result<Response, WebError> {
    require_federation_enabled(&state).await?;
    let bid = BoardId(board_id);
    if !is_board_guest_public(&state, bid).await? {
        return Err(WebError::NotFound("Outbox not found".to_string()));
    }
    let rows: Vec<(i64, i64, String, String, String, chrono::DateTime<Utc>)> = sqlx::query_as(
        "SELECT p.id, p.topic_id, p.subject, p.body_html_cache, p.author_name_snapshot, p.created_at
         FROM posts p
         JOIN topics t ON t.id = p.topic_id
         WHERE p.board_id = $1
           AND p.is_approved = TRUE AND p.deleted_at IS NULL
           AND t.is_approved = TRUE AND t.deleted_at IS NULL
         ORDER BY p.created_at DESC, p.id DESC
         LIMIT 20",
    )
    .bind(board_id)
    .fetch_all(&state.pool)
    .await
    .map_err(bw_db::error::DbError::from)?;

    let actor_id = abs_url(&state, &format!("/federation/boards/{board_id}"));
    let followers_url = abs_url(&state, &format!("/federation/boards/{board_id}/followers"));
    let items: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|(pid, tid, subject, html, author, ts)| {
            let note_id = abs_url(&state, &format!("/federation/posts/{pid}"));
            let post_url = abs_url(&state, &format!("/posts/{pid}"));
            let context_url = abs_url(&state, &format!("/federation/topics/{tid}/context"));
            // FEP-1b12 Group Announce wrapping Create(Note) + FEP-7888 topic context
            serde_json::json!({
                "id": format!("{note_id}#announce"),
                "type": "Announce",
                "actor": actor_id,
                "published": ts.to_rfc3339(),
                "to": ["https://www.w3.org/ns/activitystreams#Public"],
                "cc": [followers_url],
                "object": {
                    "id": format!("{note_id}#create"),
                    "type": "Create",
                    "actor": actor_id,
                    "published": ts.to_rfc3339(),
                    "to": ["https://www.w3.org/ns/activitystreams#Public"],
                    "cc": [followers_url],
                    "object": {
                        "id": note_id,
                        "type": "Note",
                        "attributedTo": actor_id,
                        "audience": actor_id,
                        "context": context_url,
                        "name": subject,
                        "content": format!("<p><strong>{}</strong></p>{}", author, html),
                        "url": post_url,
                        "published": ts.to_rfc3339(),
                        "to": ["https://www.w3.org/ns/activitystreams#Public"],
                    }
                }
            })
        })
        .collect();

    Ok(json_with_ct(
        ACTIVITY_JSON_CT,
        serde_json::json!({
            "@context": "https://www.w3.org/ns/activitystreams",
            "id": abs_url(&state, &format!("/federation/boards/{board_id}/outbox")),
            "type": "OrderedCollection",
            "totalItems": items.len(),
            "orderedItems": items,
        }),
    ))
}

/// `GET /federation/boards/{id}/followers` — `OrderedCollection` follower count.
pub async fn federation_board_followers_get(
    State(state): State<AppState>,
    Path(board_id): Path<i64>,
) -> Result<Response, WebError> {
    require_federation_enabled(&state).await?;
    let bid = BoardId(board_id);
    if !is_board_guest_public(&state, bid).await? {
        return Err(WebError::NotFound("Followers not found".to_string()));
    }
    let count = FederationRepo::count_followers(&state.pool, Some(bid)).await?;
    Ok(json_with_ct(
        ACTIVITY_JSON_CT,
        serde_json::json!({
            "@context": "https://www.w3.org/ns/activitystreams",
            "id": abs_url(&state, &format!("/federation/boards/{board_id}/followers")),
            "type": "OrderedCollection",
            "totalItems": count,
        }),
    ))
}

/// `GET /federation/posts/{id}` — Public ActivityPub `Note` object.
pub async fn federation_post_object_get(
    State(state): State<AppState>,
    Path(post_id): Path<i64>,
) -> Result<Response, WebError> {
    require_federation_enabled(&state).await?;
    let Some(post) = ForumRepo::get_post(&state.pool, PostId(post_id)).await? else {
        return Err(WebError::NotFound("Post not found".to_string()));
    };
    if !post.is_approved || post.deleted_at.is_some() {
        return Err(WebError::NotFound("Post not found".to_string()));
    }
    if !is_board_guest_public(&state, BoardId(post.board_id)).await? {
        return Err(WebError::NotFound("Post not found".to_string()));
    }
    let actor_id = abs_url(&state, &format!("/federation/boards/{}", post.board_id));
    let context_url = abs_url(
        &state,
        &format!("/federation/topics/{}/context", post.topic_id),
    );
    Ok(json_with_ct(
        ACTIVITY_JSON_CT,
        serde_json::json!({
            "@context": "https://www.w3.org/ns/activitystreams",
            "id": abs_url(&state, &format!("/federation/posts/{post_id}")),
            "type": "Note",
            "attributedTo": actor_id,
            "audience": actor_id,
            "context": context_url,
            "name": post.subject,
            "content": post.body_html_cache,
            "url": abs_url(&state, &format!("/posts/{post_id}")),
            "published": post.created_at.to_rfc3339(),
            "to": ["https://www.w3.org/ns/activitystreams#Public"],
        }),
    ))
}

/// `GET /federation/topics/{id}/context` — `FEP-7888` `OrderedCollection` of posts in a public topic (`BP-060`).
pub async fn federation_topic_context_get(
    State(state): State<AppState>,
    Path(topic_id): Path<i64>,
) -> Result<Response, WebError> {
    require_federation_enabled(&state).await?;
    let Some(topic) = ForumRepo::get_topic(&state.pool, TopicId(topic_id)).await? else {
        return Err(WebError::NotFound("Topic context not found".to_string()));
    };
    if !topic.is_approved || topic.deleted_at.is_some() {
        return Err(WebError::NotFound("Topic context not found".to_string()));
    }
    if !is_board_guest_public(&state, BoardId(topic.board_id)).await? {
        return Err(WebError::NotFound("Topic context not found".to_string()));
    }
    let post_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM posts
         WHERE topic_id = $1 AND is_approved = TRUE AND deleted_at IS NULL
         ORDER BY id ASC
         LIMIT 200",
    )
    .bind(topic_id)
    .fetch_all(&state.pool)
    .await
    .map_err(bw_db::error::DbError::from)?;

    let actor_id = abs_url(&state, &format!("/federation/boards/{}", topic.board_id));
    let items: Vec<String> = post_ids
        .into_iter()
        .map(|pid| abs_url(&state, &format!("/federation/posts/{pid}")))
        .collect();
    Ok(json_with_ct(
        ACTIVITY_JSON_CT,
        serde_json::json!({
            "@context": "https://www.w3.org/ns/activitystreams",
            "id": abs_url(&state, &format!("/federation/topics/{topic_id}/context")),
            "type": "OrderedCollection",
            "name": topic.title,
            "attributedTo": actor_id,
            "audience": actor_id,
            "totalItems": items.len(),
            "orderedItems": items,
        }),
    ))
}

/// `POST /federation/inbox` — Site-level signed ActivityPub inbox.
pub async fn federation_site_inbox_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, WebError> {
    handle_inbox_post(&state, None, &headers, &body).await
}

/// `POST /federation/boards/{id}/inbox` — Per-board signed ActivityPub inbox.
pub async fn federation_board_inbox_post(
    State(state): State<AppState>,
    Path(board_id): Path<i64>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, WebError> {
    let bid = BoardId(board_id);
    require_federation_enabled(&state).await?;
    if !is_board_guest_public(&state, bid).await? {
        return Err(WebError::NotFound("Inbox not found".to_string()));
    }
    handle_inbox_post(&state, Some(bid), &headers, &body).await
}

async fn handle_inbox_post(
    state: &AppState,
    board_id: Option<BoardId>,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Response, WebError> {
    require_federation_enabled(state).await?;

    // Require HTTP Signature header & verify SHA-256 Digest integrity against raw body
    let has_sig = headers
        .get("signature")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.contains("keyId=") && s.contains("signature="));
    if !has_sig {
        return Err(WebError::Unauthorized(
            "Missing or malformed HTTP Signature header".to_string(),
        ));
    }
    let expected_digest = format!(
        "SHA-256={}",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(body))
    );
    let supplied_digest = headers
        .get("digest")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if supplied_digest != expected_digest {
        return Err(WebError::Unauthorized(
            "HTTP Digest header mismatch".to_string(),
        ));
    }

    let activity: serde_json::Value = serde_json::from_slice(body)
        .map_err(|e| WebError::BadRequest(format!("Invalid ActivityPub JSON: {e}")))?;
    let act_type = activity.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let actor_uri = activity
        .get("actor")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if actor_uri.is_empty() || !actor_uri.starts_with("https://") {
        return Err(WebError::BadRequest(
            "Activity actor must be an https:// URI".to_string(),
        ));
    }

    let remote_domain = url::Url::parse(actor_uri)
        .ok()
        .and_then(|u| u.host_str().map(FederationRepo::normalize_domain))
        .unwrap_or_default();
    let block_policy = FederationRepo::domain_block_policy(&state.pool, &remote_domain).await?;
    if block_policy.as_deref() == Some("suspend") {
        return Err(WebError::Forbidden(
            "Federation with this domain is suspended.".to_string(),
        ));
    }

    match act_type {
        "Follow" => {
            let inbox_uri = activity
                .get("inbox")
                .and_then(|v| v.as_str())
                .filter(|s| s.starts_with("https://"))
                .map_or_else(
                    || format!("{}/inbox", actor_uri.trim_end_matches('/')),
                    ToOwned::to_owned,
                );
            let follow_id = activity
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            FederationRepo::upsert_follower(
                &state.pool,
                board_id,
                actor_uri,
                &inbox_uri,
                &follow_id,
            )
            .await?;

            let local_actor_url = match board_id {
                Some(bid) => abs_url(state, &format!("/federation/boards/{}", bid.0)),
                None => abs_url(state, "/federation/actor"),
            };
            let local_actor_key = match board_id {
                Some(bid) => format!("board:{}", bid.0),
                None => "site".to_string(),
            };
            let accept = serde_json::json!({
                "@context": "https://www.w3.org/ns/activitystreams",
                "id": format!("{local_actor_url}#accept-{}", uuid::Uuid::new_v4()),
                "type": "Accept",
                "actor": local_actor_url,
                "object": activity,
            });
            let _ = JobsRepo::enqueue(
                &state.pool,
                "ap.deliver",
                serde_json::json!({
                    "actor_key": local_actor_key,
                    "inbox_url": inbox_uri,
                    "activity": accept,
                }),
                2,
                None,
                3,
            )
            .await;
        }
        "Undo" => {
            let inner_type = activity
                .get("object")
                .and_then(|o| o.get("type"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if inner_type == "Follow" {
                FederationRepo::remove_follower(&state.pool, board_id, actor_uri).await?;
            }
        }
        "Announce" => {
            if let Some(bid) = board_id {
                ingest_subscribed_federated_activity(
                    state,
                    bid,
                    actor_uri,
                    &remote_domain,
                    block_policy.as_deref(),
                    &activity,
                )
                .await?;
            }
        }
        "Create" => {
            if let Some(bid) = board_id
                && activity
                    .get("object")
                    .and_then(|o| o.get("inReplyTo"))
                    .is_none()
            {
                ingest_subscribed_federated_activity(
                    state,
                    bid,
                    actor_uri,
                    &remote_domain,
                    block_policy.as_deref(),
                    &activity,
                )
                .await?;
            } else if FederationRepo::allow_remote_replies(&state.pool).await? {
                ingest_remote_ap_reply(
                    state,
                    board_id,
                    actor_uri,
                    &remote_domain,
                    block_policy.as_deref(),
                    &activity,
                )
                .await?;
            }
        }
        _ => {}
    }

    Ok((StatusCode::ACCEPTED, "Accepted").into_response())
}

async fn ingest_remote_ap_reply(
    state: &AppState,
    expected_board_id: Option<BoardId>,
    actor_uri: &str,
    remote_domain: &str,
    block_policy: Option<&str>,
    activity: &serde_json::Value,
) -> Result<(), WebError> {
    let Some(obj) = activity.get("object") else {
        return Ok(());
    };
    if obj.get("type").and_then(|v| v.as_str()) != Some("Note") {
        return Ok(());
    }
    let activity_id = activity
        .get("id")
        .or_else(|| obj.get("id"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if activity_id.is_empty()
        || FederationRepo::has_remote_activity(&state.pool, activity_id).await?
    {
        return Ok(());
    }
    let Some(in_reply_to) = obj.get("inReplyTo").and_then(|v| v.as_str()) else {
        return Ok(());
    };
    let Some(target_post_id) = extract_local_post_id_from_uri(in_reply_to) else {
        return Ok(());
    };
    let Some(target_post) = ForumRepo::get_post(&state.pool, PostId(target_post_id)).await? else {
        return Ok(());
    };
    if let Some(exp_bid) = expected_board_id
        && target_post.board_id != exp_bid.0
    {
        return Ok(());
    }
    if !target_post.is_approved
        || target_post.deleted_at.is_some()
        || !is_board_guest_public(state, BoardId(target_post.board_id)).await?
    {
        return Ok(());
    }
    let Some(topic) = ForumRepo::get_topic(&state.pool, TopicId(target_post.topic_id)).await?
    else {
        return Ok(());
    };
    if topic.is_locked || !topic.is_approved || topic.deleted_at.is_some() {
        return Ok(());
    }

    let raw_html = obj
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if raw_html.is_empty() {
        return Ok(());
    }
    let safe_html = sanitize_html(raw_html);
    let plain_text = strip_html_tags_plain(&safe_html);
    if plain_text.trim().is_empty() {
        return Ok(());
    }

    let handle_part = actor_uri
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("remote")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-' || *c == '.')
        .take(32)
        .collect::<String>();
    let author_snapshot = format!("@{handle_part}@{remote_domain} (Fediverse)");
    let moderate = FederationRepo::moderate_remote_replies(&state.pool).await?;
    let is_approved = !moderate && block_policy != Some("silence");
    let subject = format!("Re: {}", topic.title);

    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(bw_db::error::DbError::from)?;
    let post_id: i64 = sqlx::query_scalar(
        "INSERT INTO posts (
            topic_id, board_id, author_id, author_name_snapshot, subject,
            body_raw, body_format, body_html_cache, render_version, is_approved, search_tsv
         )
         VALUES ($1, $2, NULL, $3, $4, $5, 'markdown', $6, 1, $7, to_tsvector('english', $5))
         RETURNING id",
    )
    .bind(topic.id)
    .bind(topic.board_id)
    .bind(&author_snapshot)
    .bind(&subject)
    .bind(&plain_text)
    .bind(&safe_html)
    .bind(is_approved)
    .fetch_one(&mut *tx)
    .await
    .map_err(bw_db::error::DbError::from)?;

    if is_approved {
        sqlx::query(
            "UPDATE topics
             SET reply_count = reply_count + 1, last_post_id = $2, last_post_at = NOW()
             WHERE id = $1",
        )
        .bind(topic.id)
        .bind(post_id)
        .execute(&mut *tx)
        .await
        .map_err(bw_db::error::DbError::from)?;
        sqlx::query(
            "UPDATE boards
             SET post_count = post_count + 1, last_post_id = $2, last_post_at = NOW()
             WHERE id = $1",
        )
        .bind(topic.board_id)
        .bind(post_id)
        .execute(&mut *tx)
        .await
        .map_err(bw_db::error::DbError::from)?;
    }
    tx.commit().await.map_err(bw_db::error::DbError::from)?;

    FederationRepo::record_remote_post(
        &state.pool,
        activity_id,
        actor_uri,
        remote_domain,
        PostId(post_id),
    )
    .await?;
    Ok(())
}

fn extract_local_post_id_from_uri(uri: &str) -> Option<i64> {
    let parsed = url::Url::parse(uri).ok()?;
    let path = parsed.path().trim_end_matches('/');
    let rest = path
        .rsplit_once("/federation/posts/")
        .or_else(|| path.rsplit_once("/posts/"))
        .map(|(_, tail)| tail)?;
    rest.parse::<i64>().ok().filter(|&id| id > 0)
}

fn strip_html_tags_plain(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Enqueues outbound ActivityPub fanout jobs when a public post is created.
pub async fn maybe_enqueue_ap_post_fanout(state: &AppState, board_id: BoardId, post_id: PostId) {
    if !state.allow_guest_access.load(Ordering::Relaxed) {
        return;
    }
    if !FederationRepo::is_enabled(&state.pool)
        .await
        .unwrap_or(false)
    {
        return;
    }
    if !is_board_guest_public(state, board_id)
        .await
        .unwrap_or(false)
    {
        return;
    }
    let Ok(followers) = FederationRepo::list_followers_for_board(&state.pool, Some(board_id)).await
    else {
        return;
    };
    if followers.is_empty() {
        return;
    }
    let Ok(Some(post)) = ForumRepo::get_post(&state.pool, post_id).await else {
        return;
    };
    let actor_id = abs_url(state, &format!("/federation/boards/{}", board_id.0));
    let followers_url = abs_url(
        state,
        &format!("/federation/boards/{}/followers", board_id.0),
    );
    let note_id = abs_url(state, &format!("/federation/posts/{}", post.id));
    let context_url = abs_url(
        state,
        &format!("/federation/topics/{}/context", post.topic_id),
    );
    // FEP-1b12 board Group Announce(Create(Note)) + FEP-7888 topic context (`BP-060`)
    let activity = serde_json::json!({
        "@context": "https://www.w3.org/ns/activitystreams",
        "id": format!("{note_id}#announce"),
        "type": "Announce",
        "actor": actor_id,
        "published": post.created_at.to_rfc3339(),
        "to": ["https://www.w3.org/ns/activitystreams#Public"],
        "cc": [followers_url],
        "object": {
            "id": format!("{note_id}#create"),
            "type": "Create",
            "actor": actor_id,
            "published": post.created_at.to_rfc3339(),
            "to": ["https://www.w3.org/ns/activitystreams#Public"],
            "cc": [followers_url],
            "object": {
                "id": note_id,
                "type": "Note",
                "attributedTo": actor_id,
                "audience": actor_id,
                "context": context_url,
                "name": post.subject,
                "content": post.body_html_cache,
                "url": abs_url(state, &format!("/posts/{}", post.id)),
                "published": post.created_at.to_rfc3339(),
                "to": ["https://www.w3.org/ns/activitystreams#Public"],
            }
        }
    });
    for f in followers {
        let host = url::Url::parse(&f.follower_inbox_uri)
            .ok()
            .and_then(|u| u.host_str().map(FederationRepo::normalize_domain))
            .unwrap_or_default();
        if FederationRepo::domain_block_policy(&state.pool, &host)
            .await
            .ok()
            .flatten()
            .as_deref()
            == Some("suspend")
        {
            continue;
        }
        let _ = JobsRepo::enqueue(
            &state.pool,
            "ap.deliver",
            serde_json::json!({
                "actor_key": format!("board:{}", board_id.0),
                "inbox_url": f.follower_inbox_uri,
                "activity": activity,
            }),
            3,
            None,
            4,
        )
        .await;
    }
}

/// Worker execution for `"ap.deliver"`: SSRF-checks target inbox, signs request with actor's
/// decrypted P-256 key, and delivers `application/activity+json`.
pub async fn deliver_ap_activity(
    state: &AppState,
    actor_key: &str,
    inbox_url: &str,
    activity: &serde_json::Value,
) -> Result<(), String> {
    if !state.allow_guest_access.load(Ordering::Relaxed) {
        return Ok(());
    }
    let parsed = url::Url::parse(inbox_url).map_err(|e| format!("invalid inbox url: {e}"))?;
    if let Some(host) = parsed.host_str()
        && FederationRepo::domain_block_policy(&state.pool, host)
            .await
            .ok()
            .flatten()
            .as_deref()
            == Some("suspend")
    {
        return Ok(());
    }
    validate_outbound_url(&parsed)
        .await
        .map_err(|e| format!("SSRF blocked inbox url: {e}"))?;

    let key_rec = ensure_actor_key(state, actor_key)
        .await
        .map_err(|e| format!("actor key error: {e:?}"))?;
    let enc_blob = base64::engine::general_purpose::STANDARD
        .decode(key_rec.pkcs8_encrypted.trim())
        .map_err(|e| format!("decode actor key: {e}"))?;
    let pkcs8_bytes = state
        .webhook_keyring
        .decrypt(actor_key.as_bytes(), &enc_blob)
        .map_err(|e| format!("decrypt actor key: {e}"))?;
    let rng = SystemRandom::new();
    let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &pkcs8_bytes, &rng)
        .map_err(|_| "parse P-256 key".to_string())?;

    let body = serde_json::to_vec(activity).map_err(|e| e.to_string())?;
    let digest = format!(
        "SHA-256={}",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(&body))
    );
    let date_hdr = Utc::now().format("%a, %d %b %Y %H:%M:%S GMT").to_string();
    let host_hdr = parsed.host_str().unwrap_or("localhost");
    let signing_string = format!(
        "(request-target): post {}\nhost: {}\ndate: {}\ndigest: {}",
        parsed.path(),
        host_hdr,
        date_hdr,
        digest
    );
    let sig = kp
        .sign(&rng, signing_string.as_bytes())
        .map_err(|_| "sign HTTP signature".to_string())?;
    let sig_b64 = base64::engine::general_purpose::STANDARD.encode(sig.as_ref());

    let key_id = if let Some(bid) = actor_key.strip_prefix("board:") {
        format!(
            "{}#main-key",
            abs_url(state, &format!("/federation/boards/{bid}"))
        )
    } else {
        format!("{}#main-key", abs_url(state, "/federation/actor"))
    };
    let sig_header = format!(
        "keyId=\"{key_id}\",algorithm=\"ecdsa-p256-sha256\",headers=\"(request-target) host date digest\",signature=\"{sig_b64}\""
    );

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(parsed)
        .header(header::CONTENT_TYPE, ACTIVITY_JSON_CT)
        .header(header::DATE, date_hdr)
        .header("Digest", digest)
        .header("Signature", sig_header)
        .body(body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("remote inbox returned HTTP {}", resp.status()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 3. Admin Federation Defederation Blocklist & v1.3 Tags / @mention Suggest
// ---------------------------------------------------------------------------

pub async fn admin_federation_block_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<DomainBlockForm>,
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
    let rec = FederationRepo::block_domain(
        &state.pool,
        &form.domain,
        form.policy.as_deref().unwrap_or("suspend"),
        form.reason.as_deref().unwrap_or(""),
        Some(sess.user.user_id()),
    )
    .await?;
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.federation.block_domain",
        "ap_domain_block",
        None,
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "domain": rec.domain, "policy": rec.policy }),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/settings")).into_response())
}

pub async fn admin_federation_unblock_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<DomainUnblockForm>,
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
    FederationRepo::unblock_domain(&state.pool, &form.domain).await?;
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.federation.unblock_domain",
        "ap_domain_block",
        None,
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "domain": form.domain }),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/settings")).into_response())
}

/// RBAC-filtered Topic Tag discovery page (`GET /tags/{slug}`).
pub async fn tag_topics_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Path(slug): Path<String>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.settings.feature_tags {
        return Err(WebError::NotFound(
            "Topic tags feature is disabled.".to_string(),
        ));
    }
    let Some(tag) = TagRepo::find_by_slug(&state.pool, &slug).await? else {
        return Err(WebError::NotFound("Tag not found".to_string()));
    };
    let topics =
        TagRepo::list_topics_by_tag_rbac(&state.pool, tag.id, &ctx.allowed_boards, 50).await?;
    let topics_vm: Vec<serde_json::Value> = topics
        .into_iter()
        .map(|t| {
            serde_json::json!({
                "id": t.topic_id,
                "title": t.topic_title,
                "url": state.urls.url_for(&resource_path("topics", t.topic_id, &t.topic_slug)),
                "board_name": t.board_name,
                "board_url": state.urls.url_for(&resource_path("boards", t.board_id, &t.board_slug)),
                "author_name": t.author_name_snapshot,
                "reply_count": t.reply_count,
                "last_post_label": fmt_time(t.last_post_at).1,
            })
        })
        .collect();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/tag_view.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: format!("Tag: #{}", tag.name) },
            "theme": theme,
            "page_title": format!("Tag #{}", tag.name),
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": auth.session.as_ref().is_some_and(|s| s.identity.is_admin),
            "viewer_is_staff": auth.session.as_ref().is_some_and(|s| s.identity.is_staff || s.identity.is_admin),
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "tag": tag,
            "topics": topics_vm,
        }),
    )?;
    Ok(Html(html).into_response())
}

/// Topic OP or board moderator updates optional freeform tags (`POST /topics/{id}/tags`).
pub async fn topic_tags_update_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(topic_id): Path<i64>,
    Form(form): Form<TopicTagsForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    if !ctx.settings.feature_tags {
        return Err(WebError::NotFound(
            "Topic tags feature is disabled.".to_string(),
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
            "Only the topic author or a moderator can update tags.".to_string(),
        ));
    }
    TagRepo::sync_topic_tags(&state.pool, TopicId(topic.id), &form.tags).await?;
    Ok(Redirect::to(
        &state
            .urls
            .url_for(&resource_path("topics", topic.id, &topic.slug)),
    )
    .into_response())
}

/// Authenticated `@mention` autocomplete JSON endpoint (`GET /api/users/suggest?q=...`).
pub async fn user_mention_suggest_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<UserSuggestQuery>,
) -> Result<Response, WebError> {
    if auth.session.is_none() {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    }
    let (settings, _) = state.load_site_metadata().await?;
    if !settings.feature_mentions {
        return Ok(Json(serde_json::json!({ "users": [] })).into_response());
    }
    let prefix =
        q.q.as_deref()
            .map(str::trim)
            .unwrap_or("")
            .trim_start_matches('@')
            .to_ascii_lowercase();
    if prefix.is_empty() || prefix.len() > 32 {
        return Ok(Json(serde_json::json!({ "users": [] })).into_response());
    }
    let like_pat = format!("{prefix}%");
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT username, display_name
         FROM users
         WHERE status = 'active'
           AND (lower(username) LIKE $1 OR lower(display_name) LIKE $1)
         ORDER BY post_count DESC, username ASC
         LIMIT 8",
    )
    .bind(&like_pat)
    .fetch_all(&state.pool)
    .await
    .map_err(bw_db::error::DbError::from)?;

    let users: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|(u, d)| serde_json::json!({ "username": u, "display_name": d }))
        .collect();
    Ok(Json(serde_json::json!({ "users": users })).into_response())
}

// ---------------------------------------------------------------------------
// BP-061: Allowlist-Only Opt-In Subscribed Federated Boards
// ---------------------------------------------------------------------------

async fn ingest_subscribed_federated_activity(
    state: &AppState,
    board_id: BoardId,
    actor_uri: &str,
    remote_domain: &str,
    block_policy: Option<&str>,
    activity: &serde_json::Value,
) -> Result<(), WebError> {
    let settings = SettingsRepo::load_all(&state.pool).await?;
    if !settings.feature_subscribed_boards {
        return Ok(());
    }
    if block_policy == Some("suspend") {
        return Ok(());
    }
    // Strictly allowlist-only: actor_uri MUST match an active subscription on this board.
    let Some(sub) =
        FederationRepo::find_active_subscription(&state.pool, board_id, actor_uri).await?
    else {
        return Ok(());
    };
    let recent_cnt = FederationRepo::count_recent_ingested_topics(&state.pool, board_id).await?;
    if recent_cnt >= i64::from(sub.hourly_rate_limit) {
        return Ok(());
    }

    // Unwrap Announce(Create(Note)) or Announce(Note) or Create(Note)
    let inner_obj = match activity.get("object") {
        Some(o) if o.get("type").and_then(|v| v.as_str()) == Some("Create") => o.get("object"),
        other => other,
    };
    let Some(note) = inner_obj else {
        return Ok(());
    };
    let note_type = note.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(note_type, "Note" | "Page" | "Article") {
        return Ok(());
    }

    let activity_id = note
        .get("id")
        .or_else(|| activity.get("id"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if activity_id.is_empty()
        || FederationRepo::has_remote_activity(&state.pool, activity_id).await?
    {
        return Ok(());
    }

    let raw_html = note
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if raw_html.is_empty() {
        return Ok(());
    }
    // Strictly sanitize via ammonia; NEVER enqueue external image mirroring on federated posts.
    let safe_html = sanitize_html(raw_html);
    let plain = strip_html_tags_plain(&safe_html);
    if plain.trim().is_empty() {
        return Ok(());
    }
    let title: String = note
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(180).collect())
        .unwrap_or_else(|| plain.chars().take(80).collect());
    let slug = crate::url::slugify(&title);
    let origin_url = note
        .get("url")
        .or_else(|| note.get("id"))
        .and_then(|v| v.as_str())
        .filter(|u| u.starts_with("https://"))
        .unwrap_or("")
        .to_string();
    let author_label = format!("@{remote_domain} (Federated)");
    let is_approved = block_policy != Some("silence");

    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(bw_db::error::DbError::from)?;
    let topic_id: i64 = sqlx::query_scalar(
        "INSERT INTO topics (
            board_id, author_id, author_name_snapshot, title, slug,
            is_approved, is_federated, remote_origin_url
         )
         VALUES ($1, NULL, $2, $3, $4, $5, TRUE, $6)
         RETURNING id",
    )
    .bind(board_id.0)
    .bind(&author_label)
    .bind(&title)
    .bind(&slug)
    .bind(is_approved)
    .bind(&origin_url)
    .fetch_one(&mut *tx)
    .await
    .map_err(bw_db::error::DbError::from)?;

    let post_id: i64 = sqlx::query_scalar(
        "INSERT INTO posts (
            topic_id, board_id, author_id, author_name_snapshot, subject,
            body_raw, body_format, body_html_cache, render_version, is_approved, search_tsv
         )
         VALUES ($1, $2, NULL, $3, $4, $5, 'markdown', $6, 1, $7, to_tsvector('english', $5))
         RETURNING id",
    )
    .bind(topic_id)
    .bind(board_id.0)
    .bind(&author_label)
    .bind(&title)
    .bind(&plain)
    .bind(&safe_html)
    .bind(is_approved)
    .fetch_one(&mut *tx)
    .await
    .map_err(bw_db::error::DbError::from)?;

    sqlx::query(
        "UPDATE topics SET first_post_id = $2, last_post_id = $2, last_post_at = NOW() WHERE id = $1",
    )
    .bind(topic_id)
    .bind(post_id)
    .execute(&mut *tx)
    .await
    .map_err(bw_db::error::DbError::from)?;

    if is_approved {
        sqlx::query(
            "UPDATE boards SET topic_count = topic_count + 1, post_count = post_count + 1, last_post_id = $2 WHERE id = $1",
        )
        .bind(board_id.0)
        .bind(post_id)
        .execute(&mut *tx)
        .await
        .map_err(bw_db::error::DbError::from)?;
    }
    sqlx::query("UPDATE ap_board_subscriptions SET last_synced_at = NOW() WHERE id = $1")
        .bind(sub.id)
        .execute(&mut *tx)
        .await
        .map_err(bw_db::error::DbError::from)?;
    tx.commit().await.map_err(bw_db::error::DbError::from)?;

    FederationRepo::record_remote_post(
        &state.pool,
        activity_id,
        actor_uri,
        remote_domain,
        PostId(post_id),
    )
    .await?;
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct AdminBoardSubCreateForm {
    pub _csrf: Option<String>,
    pub board_id: i64,
    pub remote_actor_uri: String,
    pub remote_inbox_uri: Option<String>,
    pub mode: Option<String>,
    pub max_retained_topics: Option<i32>,
    pub hourly_rate_limit: Option<i32>,
}

#[derive(Debug, Deserialize)]
pub struct AdminBoardSubDeleteForm {
    pub _csrf: Option<String>,
}

pub async fn admin_federation_sub_create_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Form(form): Form<AdminBoardSubCreateForm>,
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
    let actor = form.remote_actor_uri.trim();
    if !actor.starts_with("https://") {
        return Err(WebError::BadRequest(
            "Remote Group actor URI must start with https://.".to_string(),
        ));
    }
    let domain = url::Url::parse(actor)
        .ok()
        .and_then(|u| u.host_str().map(FederationRepo::normalize_domain))
        .ok_or_else(|| WebError::BadRequest("Invalid remote actor URI.".to_string()))?;
    if FederationRepo::domain_block_policy(&state.pool, &domain)
        .await?
        .as_deref()
        == Some("suspend")
    {
        return Err(WebError::Forbidden(
            "Cannot subscribe to a suspended federation domain.".to_string(),
        ));
    }
    let inbox = form
        .remote_inbox_uri
        .as_deref()
        .map(str::trim)
        .filter(|s| s.starts_with("https://"))
        .map_or_else(
            || format!("{}/inbox", actor.trim_end_matches('/')),
            ToOwned::to_owned,
        );
    let sub_id = FederationRepo::upsert_board_subscription(
        &state.pool,
        BoardId(form.board_id),
        actor,
        &inbox,
        &domain,
        form.mode.as_deref().unwrap_or("read_only"),
        form.max_retained_topics.unwrap_or(200),
        form.hourly_rate_limit.unwrap_or(30),
    )
    .await?;

    // Enqueue outbound Follow activity via existing signed ap.deliver job pipeline
    let local_actor = abs_url(&state, &format!("/federation/boards/{}", form.board_id));
    let follow_act = serde_json::json!({
        "@context": "https://www.w3.org/ns/activitystreams",
        "id": format!("{local_actor}#follow-{sub_id}"),
        "type": "Follow",
        "actor": local_actor,
        "object": actor,
    });
    let _ = JobsRepo::enqueue(
        &state.pool,
        "ap.deliver",
        serde_json::json!({
            "actor_key": format!("board:{}", form.board_id),
            "inbox_url": inbox,
            "activity": follow_act,
        }),
        3,
        None,
        3,
    )
    .await;

    let _ = AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.federation_sub_created",
        "board_subscription",
        Some(sub_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "board_id": form.board_id, "remote_actor": actor }),
    )
    .await;
    Ok(Redirect::to(&state.urls.url_for("/admin/settings#section-federation")).into_response())
}

pub async fn admin_federation_sub_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(sub_id): Path<i64>,
    Form(form): Form<AdminBoardSubDeleteForm>,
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
    FederationRepo::delete_board_subscription(&state.pool, sub_id).await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/settings#section-federation")).into_response())
}
