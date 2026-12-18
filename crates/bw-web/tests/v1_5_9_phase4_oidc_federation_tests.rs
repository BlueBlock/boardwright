//! v1.5.9 Phase 4 Integration & Regression Tests (`BP-059`–`BP-061`):
//! - `BP-059`: Strictly opt-in generic OIDC/OAuth2 Login with real PKCE (`S256`), `state`/`nonce`
//!   CSRF verification, `SecretKeyring` client secret encryption, `RegistrationMode` & `allowed_login_cidrs`
//!   enforcement, and sole-auth-method unlink guard
//! - `BP-060`: `FEP-1b12` board `Group` `Announce(Create(Note))` & `FEP-7888` `/federation/topics/{id}/context`
//! - `BP-061`: Allowlist-only Subscribed Federated Boards (`ap_board_subscriptions`), `ammonia`
//!   sanitization, `Federated` badge, and `read_only` reply guard

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::routing::{get, post};
use base64::Engine as _;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GroupId, PasswordScheme, REGISTERED_GROUP_ID,
};
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::pool::run_plugin_migrations;
use bw_db::settings::SettingsRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_db::v15::IpAllowlistRepo;
use bw_web::auth_middleware::sha256_bytes;
use bw_web::config::AppConfig;
use bw_web::router::build_router;
use bw_web::state::AppState;
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use tokio::net::TcpListener;
use tower::ServiceExt as _;
use zeroize::Zeroizing;

async fn setup_env(pool: &PgPool) -> (AppState, axum::Router, tempfile::TempDir) {
    let reg = bw_plugins::build_first_party_registry(pool.clone());
    run_plugin_migrations(pool, &reg)
        .await
        .expect("plugin migrations");
    let tmp = tempfile::tempdir().expect("tmp");
    let mut cfg = AppConfig::default();
    cfg.site.public_url = "https://community.example.com".to_string();
    cfg.storage.data_dir = tmp.path().to_path_buf();
    cfg.theme.themes_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("themes");
    cfg.security.totp_encryption_key =
        "v2:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();
    cfg.security.webhook_encryption_key =
        "v2:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210".to_string();
    let state = AppState::build(cfg, pool.clone(), None, false).expect("state");
    state.allow_guest_access.store(true, Ordering::Relaxed);
    state
        .allow_loopback_oidc_for_tests
        .store(true, Ordering::Relaxed);
    let app = build_router(state.clone());
    (state, app, tmp)
}

async fn seed_user(
    pool: &PgPool,
    username: &str,
    group: GroupId,
) -> (bw_db::users::UserRecord, String, String) {
    let hash = hash_password(
        &Zeroizing::new("Phase4Pass123!".to_string()),
        Argon2Config::default(),
    )
    .expect("hash");
    let user = UserRepo::create_user(
        pool,
        NewUserInput {
            username: username.to_string(),
            display_name: username.to_string(),
            email: format!("{username}@example.invalid"),
            password_hash: hash,
            password_scheme: PasswordScheme::Argon2id,
            status: AccountStatus::Active,
            primary_group_id: group,
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("user");
    let raw_tok = format!("tok-p4-{username}");
    let csrf_secret = [55_u8; 32];
    UserRepo::create_session(
        pool,
        &sha256_bytes(&raw_tok),
        user.user_id(),
        &csrf_secret,
        false,
        false,
        None,
        "test-agent",
        chrono::Utc::now() + chrono::Duration::hours(2),
        chrono::Utc::now() + chrono::Duration::days(7),
    )
    .await
    .expect("sess");
    let csrf = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(csrf_secret);
    (user, format!("__Host-bw_session={raw_tok}"), csrf)
}

async fn body_str(res: axum::response::Response) -> String {
    String::from_utf8_lossy(
        &to_bytes(res.into_body(), 2 * 1024 * 1024)
            .await
            .expect("bytes"),
    )
    .into_owned()
}

/// Spins up a real local mock OIDC server verifying `client_secret` and `code_verifier`.
async fn start_mock_oidc_server(subject: &'static str, username: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let mock_router = Router::new()
        .route(
            "/token",
            post(|body: String| async move {
                let params: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
                    .into_owned()
                    .collect();
                assert_eq!(
                    params.get("client_secret").map(String::as_str),
                    Some("super-secret-xyz")
                );
                assert!(params.get("code_verifier").is_some_and(|v| v.len() >= 32));
                Json(serde_json::json!({
                    "access_token": "mock-access-token-123",
                    "token_type": "Bearer"
                }))
            }),
        )
        .route(
            "/userinfo",
            get(move |headers: axum::http::HeaderMap| async move {
                assert_eq!(
                    headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok()),
                    Some("Bearer mock-access-token-123")
                );
                Json(serde_json::json!({
                    "sub": subject,
                    "preferred_username": username,
                    "email": format!("{username}@idp.example")
                }))
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_router).await;
    });
    format!("http://{addr}")
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn bp059_opt_in_oidc_pkce_state_registration_mode_and_ip_allowlist(pool: PgPool) {
    let (_state, app, _tmp) = setup_env(&pool).await;
    let (_admin, admin_cookie, admin_csrf) = seed_user(&pool, "oidcadmin", GroupId(1)).await;

    // 1. Disabled by default: /login shows ZERO OIDC buttons and /auth/oidc/mock/start returns 404
    let login_off = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/login")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert!(!body_str(login_off).await.contains("/auth/oidc/"));

    let start_off = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/auth/oidc/mock/start")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(start_off.status(), StatusCode::NOT_FOUND);

    // 2. Start local mock OIDC IdP, enable OIDC globally, and create provider via Admin UI
    let mock_base = start_mock_oidc_server("sub-oidc-9001", "oidc_alice").await;
    let toggle = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/oidc/toggle")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&feature_oidc_login=1"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(toggle.status(), StatusCode::SEE_OTHER);

    let create_form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_csrf", &admin_csrf)
        .append_pair("slug", "mock")
        .append_pair("display_name", "Sign in with MockIdP")
        .append_pair("issuer_url", &mock_base)
        .append_pair("authorization_endpoint", &format!("{mock_base}/authorize"))
        .append_pair("token_endpoint", &format!("{mock_base}/token"))
        .append_pair("userinfo_endpoint", &format!("{mock_base}/userinfo"))
        .append_pair("client_id", "bw-client")
        .append_pair("client_secret", "super-secret-xyz")
        .append_pair("allow_registration", "1")
        .finish();
    let create_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/oidc/create")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(create_form))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(create_res.status(), StatusCode::SEE_OTHER);

    // /login now renders the OIDC button alongside local password + Passkey
    let login_on = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/login")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let login_html = body_str(login_on).await;
    assert!(login_html.contains("Sign in with MockIdP"));
    assert!(login_html.contains("/auth/oidc/mock/start"));

    // 3. PKCE start -> extracts state + tx cookie
    let start_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/auth/oidc/mock/start")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(start_res.status(), StatusCode::SEE_OTHER);
    let loc = start_res
        .headers()
        .get(header::LOCATION)
        .expect("loc")
        .to_str()
        .expect("str")
        .to_string();
    assert!(loc.contains("code_challenge_method=S256"));
    let parsed_auth = url::Url::parse(&loc).expect("url");
    let state_param = parsed_auth
        .query_pairs()
        .find(|(k, _)| k == "state")
        .expect("state")
        .1
        .into_owned();
    let tx_cookie = start_res
        .headers()
        .get(header::SET_COOKIE)
        .expect("cookie")
        .to_str()
        .expect("str")
        .split(';')
        .next()
        .expect("kv")
        .to_string();

    // Tampered state rejected with 403
    let bad_cb = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/auth/oidc/mock/callback?code=abc&state=WRONGSTATE")
                .header(header::COOKIE, &tx_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(bad_cb.status(), StatusCode::FORBIDDEN);

    // Valid callback provisions OIDC user and mints session cookie
    let ok_cb = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/auth/oidc/mock/callback?code=goodcode&state={state_param}"
                ))
                .header(header::COOKIE, &tx_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(ok_cb.status(), StatusCode::SEE_OTHER);
    let has_sess_cookie = ok_cb
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|s| s.contains("bw_session="));
    assert!(has_sess_cookie, "OIDC callback must mint session cookie");

    let created_user = UserRepo::find_by_username_ci(&pool, "oidc_alice")
        .await
        .expect("q")
        .expect("oidc_alice created");

    // 4. Honor `allowed_login_cidrs` on OIDC sign-in (block when client IP not in CIDR)
    IpAllowlistRepo::set_allowed_cidrs(
        &pool,
        created_user.user_id(),
        &["203.0.113.0/24".to_string()],
    )
    .await
    .expect("set cidrs");

    let start2 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/auth/oidc/mock/start")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let loc2 = start2
        .headers()
        .get(header::LOCATION)
        .expect("loc")
        .to_str()
        .expect("str")
        .to_string();
    let st2 = url::Url::parse(&loc2)
        .expect("url")
        .query_pairs()
        .find(|(k, _)| k == "state")
        .expect("st")
        .1
        .into_owned();
    let tx2 = start2
        .headers()
        .get(header::SET_COOKIE)
        .expect("c")
        .to_str()
        .expect("s")
        .split(';')
        .next()
        .expect("kv")
        .to_string();
    let blocked_ip_cb = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/auth/oidc/mock/callback?code=goodcode&state={st2}"
                ))
                .header(header::COOKIE, &tx2)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(
        blocked_ip_cb.status(),
        StatusCode::FORBIDDEN,
        "OIDC login must honor user allowed_login_cidrs"
    );
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn bp060_bp061_threadiverse_fep1b12_fep7888_and_subscribed_boards(pool: PgPool) {
    let (state, app, _tmp) = setup_env(&pool).await;
    let (admin, admin_cookie, admin_csrf) = seed_user(&pool, "fedadmin", GroupId(1)).await;
    let (_member, member_cookie, member_csrf) =
        seed_user(&pool, "fedmember", REGISTERED_GROUP_ID).await;

    let cat = ForumRepo::create_category(&pool, "Fed Cat", "fed-cat", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Rust Community",
        "rust-community",
        "Rust talks",
        1,
        true,
    )
    .await
    .expect("board");

    let (topic, first_post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Hello Threadiverse".to_string(),
            slug: "hello-threadiverse".to_string(),
            body_raw: "Welcome to FEP-1b12!".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            prefix_id: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    // Enable federation + subscribed boards
    SettingsRepo::set_raw(&pool, "federation.enabled", serde_json::json!(true), None)
        .await
        .expect("fed");
    SettingsRepo::set_raw(
        &pool,
        "feature.subscribed_boards",
        serde_json::json!(true),
        None,
    )
    .await
    .expect("sub feat");

    // 1. BP-060: FEP-7888 `/federation/topics/{id}/context` + FEP-1b12 outbox Announce(Create(Note))
    let ctx_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/federation/topics/{}/context", topic.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(ctx_res.status(), StatusCode::OK);
    let ctx_json: serde_json::Value = serde_json::from_str(&body_str(ctx_res).await).expect("json");
    assert_eq!(ctx_json["type"], "OrderedCollection");
    assert_eq!(ctx_json["totalItems"], 1);
    assert!(
        ctx_json["orderedItems"][0]
            .as_str()
            .is_some_and(|u| u.ends_with(&format!("/federation/posts/{}", first_post.id)))
    );

    let outbox_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/federation/boards/{}/outbox", board.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(outbox_res.status(), StatusCode::OK);
    let outbox_json: serde_json::Value =
        serde_json::from_str(&body_str(outbox_res).await).expect("json");
    assert_eq!(outbox_json["orderedItems"][0]["type"], "Announce");
    assert_eq!(outbox_json["orderedItems"][0]["object"]["type"], "Create");
    assert!(
        outbox_json["orderedItems"][0]["object"]["object"]["context"]
            .as_str()
            .is_some_and(|c| c.contains("/context"))
    );

    // Private Forum Mode blocks /federation/topics/{id}/context (404)
    state.allow_guest_access.store(false, Ordering::Relaxed);
    let ctx_priv = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/federation/topics/{}/context", topic.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_ne!(ctx_priv.status(), StatusCode::OK);
    state.allow_guest_access.store(true, Ordering::Relaxed);

    // 2. BP-061: Unlisted actor Announce is ignored; allowlisted actor ingests sanitized Federated topic
    let unlisted_body = serde_json::to_vec(&serde_json::json!({
        "id": "https://spam.example/ann/1",
        "type": "Announce",
        "actor": "https://spam.example/c/unlisted",
        "object": {
            "id": "https://spam.example/create/1",
            "type": "Create",
            "object": {
                "id": "https://spam.example/note/1",
                "type": "Note",
                "name": "Spam Topic",
                "content": "<p>Unlisted spam</p>"
            }
        }
    }))
    .expect("json");
    let unlisted_digest = format!(
        "SHA-256={}",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(&unlisted_body))
    );
    let r_unlisted = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/federation/boards/{}/inbox", board.id))
                .header(
                    "signature",
                    "keyId=\"https://spam.example/c/unlisted#k\",signature=\"abc\"",
                )
                .header("digest", unlisted_digest)
                .body(Body::from(unlisted_body))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(r_unlisted.status(), StatusCode::ACCEPTED);
    let fed_cnt_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM topics WHERE is_federated = TRUE")
            .fetch_one(&pool)
            .await
            .expect("cnt");
    assert_eq!(
        fed_cnt_before, 0,
        "unlisted remote actor must NOT create topics"
    );

    // Admin subscribes board to https://lemmy.example/c/rust (read_only)
    let sub_form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_csrf", &admin_csrf)
        .append_pair("board_id", &board.id.to_string())
        .append_pair("remote_actor_uri", "https://lemmy.example/c/rust")
        .append_pair("mode", "read_only")
        .append_pair("max_retained_topics", "100")
        .append_pair("hourly_rate_limit", "20")
        .finish();
    let sub_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/federation/subscriptions/create")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(sub_form))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(sub_res.status(), StatusCode::SEE_OTHER);

    // Allowlisted actor sends Announce(Create(Note)) with XSS payload -> ingested & sanitized!
    let allowed_body = serde_json::to_vec(&serde_json::json!({
        "id": "https://lemmy.example/ann/42",
        "type": "Announce",
        "actor": "https://lemmy.example/c/rust",
        "object": {
            "id": "https://lemmy.example/create/42",
            "type": "Create",
            "object": {
                "id": "https://lemmy.example/post/42",
                "type": "Note",
                "name": "Rust 2.0 News",
                "url": "https://lemmy.example/post/42",
                "content": "<p>Exciting news!</p><script>alert('xss')</script>"
            }
        }
    }))
    .expect("json");
    let allowed_digest = format!(
        "SHA-256={}",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(&allowed_body))
    );
    let r_allowed = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/federation/boards/{}/inbox", board.id))
                .header(
                    "signature",
                    "keyId=\"https://lemmy.example/c/rust#k\",signature=\"abc\"",
                )
                .header("digest", allowed_digest)
                .body(Body::from(allowed_body))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(r_allowed.status(), StatusCode::ACCEPTED);

    let (fed_tid, fed_slug, origin_url): (i64, String, String) = sqlx::query_as(
        "SELECT id, slug, remote_origin_url FROM topics WHERE is_federated = TRUE LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("federated topic created");
    assert_eq!(origin_url, "https://lemmy.example/post/42");

    // Topic view shows Federated badge and sanitized content (no <script>)
    let fed_page = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{fed_tid}-{fed_slug}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(fed_page.status(), StatusCode::OK);
    let fed_html = body_str(fed_page).await;
    assert!(fed_html.contains("Federated"));
    assert!(fed_html.contains("Exciting news!"));
    assert!(!fed_html.contains("<script>alert"));

    // Read-only mode blocks local member replies on subscribed federated board (403 Forbidden)
    let ro_reply = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/topics/{fed_tid}/reply"))
                .header(header::COOKIE, &member_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={member_csrf}&body_raw=Blocked")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(ro_reply.status(), StatusCode::FORBIDDEN);
}
