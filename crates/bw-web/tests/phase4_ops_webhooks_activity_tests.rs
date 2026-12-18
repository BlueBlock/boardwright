use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::routing::post;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GUEST_GROUP_ID, GroupId, PasswordScheme,
    REGISTERED_GROUP_ID,
};
use bw_db::admin::AdminRepo;
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::settings::SettingsRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_db::webhooks::{WebhookRepo, decrypt_webhook_secret};
use bw_plugins::activity::ActivityRepo;
use bw_web::auth_middleware::sha256_bytes;
use bw_web::config::AppConfig;
use bw_web::metrics::render_prometheus_metrics;
use bw_web::router::build_router;
use bw_web::state::AppState;
use bw_web::webhooks::{
    dispatch_webhook_delivery, sign_webhook_payload, sign_webhook_payload_512, webhook_crypto_key,
};
use hmac::{Hmac, Mac};
use http_body_util::BodyExt as _;
use serde_json::json;
use sha2::Sha256;
use sqlx::PgPool;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tower::ServiceExt as _;
use zeroize::Zeroizing;

fn make_cfg(data_dir: PathBuf, allow_private_webhooks: bool) -> AppConfig {
    let mut cfg = AppConfig::default();
    cfg.site.public_url = "https://community.example.com".to_string();
    cfg.site.base_path = "/".to_string();
    cfg.storage.data_dir = data_dir;
    cfg.theme.themes_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("themes");
    cfg.security.totp_encryption_key =
        "v1:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();
    cfg.security.webhook_encryption_key =
        "v1:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210".to_string();
    cfg.webhooks.allow_private_targets = allow_private_webhooks;
    cfg
}

async fn seed_user(
    pool: &PgPool,
    username: &str,
    primary_group_id: GroupId,
) -> (bw_db::users::UserRecord, String) {
    let pw = Zeroizing::new("phase4-test-pass-123".to_string());
    let hash = hash_password(&pw, Argon2Config::default()).expect("hash");
    let user = UserRepo::create_user(
        pool,
        NewUserInput {
            username: username.to_string(),
            display_name: username.to_string(),
            email: format!("{username}@example.invalid"),
            password_hash: hash,
            password_scheme: PasswordScheme::Argon2id,
            status: AccountStatus::Active,
            primary_group_id,
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("user");

    let raw_tok = format!("tok-p4-{username}");
    let csrf_secret = [31_u8; 32];
    UserRepo::create_session(
        pool,
        &sha256_bytes(&raw_tok),
        user.user_id(),
        &csrf_secret,
        false,
        false,
        None,
        "test",
        chrono::Utc::now() + chrono::Duration::hours(2),
        chrono::Utc::now() + chrono::Duration::days(7),
    )
    .await
    .expect("sess");
    (user, format!("__Host-bw_session={raw_tok}"))
}

async fn body_text(res: axum::response::Response) -> String {
    String::from_utf8(
        res.into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8 body")
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn activity_plugin_excludes_private_boards_and_respects_guest_visibility(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "General", "general", 1)
        .await
        .expect("cat");
    let public_b = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Public Lounge",
        "public-lounge",
        "Open discussion",
        1,
        true,
    )
    .await
    .expect("public_b");

    let priv_prof = AdminRepo::create_permission_profile(&pool, "Staff Only")
        .await
        .expect("priv profile");
    AdminRepo::set_board_permission(&pool, priv_prof.id, GUEST_GROUP_ID, "board.view", "deny")
        .await
        .expect("deny guest");
    AdminRepo::set_board_permission(
        &pool,
        priv_prof.id,
        REGISTERED_GROUP_ID,
        "board.view",
        "deny",
    )
    .await
    .expect("deny member");

    let private_b = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        priv_prof.id,
        "Secret Vault",
        "secret-vault",
        "Restricted",
        2,
        true,
    )
    .await
    .expect("private_b");

    let (alice, _alice_cookie) = seed_user(&pool, "alice", REGISTERED_GROUP_ID).await;

    ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(public_b.id),
            prefix_id: None,
            author_id: alice.user_id(),
            author_name_snapshot: "alice".to_string(),
            title: "Public Topic".to_string(),
            slug: "public-topic".to_string(),
            body_raw: "Hello public board".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("public topic");

    ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(private_b.id),
            prefix_id: None,
            author_id: alice.user_id(),
            author_name_snapshot: "alice".to_string(),
            title: "Secret Topic".to_string(),
            slug: "secret-topic".to_string(),
            body_raw: "Confidential secret discussion".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("private topic");

    let updated = ActivityRepo::rollup_daily(&pool, 30)
        .await
        .expect("rollup daily");
    assert!(updated >= 2);

    // Querying strictly for public_b must exclude private_b's post/topic and never mention Secret Vault.
    let public_only = ActivityRepo::load_panel_summary(&pool, &[public_b.id], 30)
        .await
        .expect("load panel summary");
    assert_eq!(public_only.total_posts, 1);
    assert_eq!(public_only.total_topics, 1);
    assert!(public_only.sparkline_svg.contains("<svg"));
    assert!(
        public_only
            .top_boards
            .iter()
            .all(|b| b.board_id == public_b.id)
    );

    let state = AppState::build(
        make_cfg(tmp.path().to_path_buf(), false),
        pool.clone(),
        None,
        true,
    )
    .expect("state");
    let app = build_router(state);

    // Guest sees board index + /plugins/activity with only Public Lounge.
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/activity")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::OK);
    let html = body_text(res).await;
    assert!(html.contains("Public Lounge"));
    assert!(!html.contains("Secret Vault"));

    // Enabling hide_stats_from_guests redirects unauthenticated /plugins/activity to /login.
    SettingsRepo::set_raw(&pool, "site.hide_stats_from_guests", json!(true), None)
        .await
        .expect("set hide_stats");
    let hidden_res = app
        .oneshot(
            Request::builder()
                .uri("/plugins/activity")
                .body(Body::empty())
                .expect("req hidden"),
        )
        .await
        .expect("res hidden");
    assert_eq!(hidden_res.status(), StatusCode::SEE_OTHER);
    let loc = hidden_res
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(loc.ends_with("/login"));
}

#[test]
fn webhook_hmac_sha256_signature_matches_spec() {
    let secret = b"whsec_synthetic_test";
    let ts = 1_733_400_000_i64;
    let body = br#"{"id":"deliv-1","event":"post.created"}"#;

    let got = sign_webhook_payload(secret, ts, body);

    type HmacSha256 = Hmac<Sha256>;
    let mut mac = <HmacSha256 as Mac>::new_from_slice(secret).expect("hmac");
    mac.update(format!("{ts}.").as_bytes());
    mac.update(body);
    let expected = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
    assert_eq!(got, expected);
}

#[derive(Clone)]
struct CapturedWebhook {
    event: String,
    delivery: String,
    timestamp: String,
    signature_256: String,
    signature_512: String,
    body: Vec<u8>,
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn webhook_ssrf_block_and_signed_live_delivery(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let (admin, _admin_cookie) = seed_user(&pool, "admin_hook", GroupId(1)).await;

    // 1. SSRF blocks 127.0.0.1 when allow_private_targets = false.
    let state_blocked = AppState::build(
        make_cfg(tmp.path().to_path_buf(), false),
        pool.clone(),
        None,
        true,
    )
    .expect("state blocked");
    let key = webhook_crypto_key(&state_blocked);
    let (blocked_hook, _blocked_sec) = WebhookRepo::create(
        &pool,
        &key,
        "Blocked Localhost",
        "http://127.0.0.1:9/hook",
        &["webhook.ping".to_string()],
        Some(admin.user_id()),
    )
    .await
    .expect("create blocked hook");

    let err = dispatch_webhook_delivery(
        &state_blocked,
        blocked_hook.id,
        "deliv-ssrf-1",
        "webhook.ping",
        &json!({"ping": true}),
        1,
    )
    .await
    .expect_err("loopback webhook must be rejected by SSRF guard");
    assert!(err.contains("SSRF"), "unexpected error: {err}");

    // 2. Bind ephemeral TcpListener and verify signed delivery when allow_private_targets = true.
    let (tx, rx) = oneshot::channel::<CapturedWebhook>();
    let tx_holder = Arc::new(Mutex::new(Some(tx)));

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral listener");
    let addr = listener.local_addr().expect("local addr");

    let receiver_app = Router::new()
        .route(
            "/hook",
            post(
                |State(holder): State<Arc<Mutex<Option<oneshot::Sender<CapturedWebhook>>>>>,
                 headers: HeaderMap,
                 body: axum::body::Bytes| async move {
                    let hdr = |name: &str| {
                        headers
                            .get(name)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string()
                    };
                    let captured = CapturedWebhook {
                        event: hdr("x-boardwright-event"),
                        delivery: hdr("x-boardwright-delivery"),
                        timestamp: hdr("x-boardwright-timestamp"),
                        signature_256: hdr("x-boardwright-signature-256"),
                        signature_512: hdr("x-boardwright-signature-512"),
                        body: body.to_vec(),
                    };
                    if let Ok(mut g) = holder.lock()
                        && let Some(sender) = g.take()
                    {
                        let _ = sender.send(captured);
                    }
                    StatusCode::OK
                },
            ),
        )
        .with_state(tx_holder);

    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, receiver_app).await;
    });

    let state_allowed = AppState::build(
        make_cfg(tmp.path().to_path_buf(), true),
        pool.clone(),
        None,
        true,
    )
    .expect("state allowed");

    let target_url = format!("http://{addr}/hook");
    let (live_hook, _plain_sec) = WebhookRepo::create(
        &pool,
        &key,
        "Ephemeral Receiver",
        &target_url,
        &["post.created".to_string()],
        Some(admin.user_id()),
    )
    .await
    .expect("create live hook");

    let envelope = json!({
        "id": "deliv-live-1",
        "event": "post.created",
        "data": { "post_id": 42 }
    });
    dispatch_webhook_delivery(
        &state_allowed,
        live_hook.id,
        "deliv-live-1",
        "post.created",
        &envelope,
        1,
    )
    .await
    .expect("live webhook delivery succeeds");

    let captured = rx.await.expect("webhook request received");
    server_handle.abort();

    assert_eq!(captured.event, "post.created");
    assert_eq!(captured.delivery, "deliv-live-1");

    let ts: i64 = captured
        .timestamp
        .parse()
        .expect("numeric timestamp header");
    let decrypted_secret =
        decrypt_webhook_secret(&key, &live_hook.secret_encrypted).expect("decrypt secret");
    let expected_sig_256 = sign_webhook_payload(&decrypted_secret, ts, &captured.body);
    let expected_sig_512 = sign_webhook_payload_512(&decrypted_secret, ts, &captured.body);
    assert_eq!(captured.signature_256, expected_sig_256);
    assert_eq!(captured.signature_512, expected_sig_512);
    assert!(captured.signature_512.starts_with("sha512="));

    let deliveries = WebhookRepo::list_recent_deliveries(&pool, 10)
        .await
        .expect("list deliveries");
    assert!(!deliveries.is_empty());
    assert_eq!(deliveries[0].webhook_id, live_hook.id);
    assert_eq!(deliveries[0].status, "delivered");
    assert_eq!(deliveries[0].response_status, Some(200));
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn admin_ops_routes_rbac_and_prometheus_metrics_work(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let (_member, member_cookie) = seed_user(&pool, "member_ops", REGISTERED_GROUP_ID).await;
    let (_admin, admin_cookie) = seed_user(&pool, "admin_ops", GroupId(1)).await;

    let state = AppState::build(
        make_cfg(tmp.path().to_path_buf(), false),
        pool.clone(),
        None,
        true,
    )
    .expect("state");
    let app = build_router(state.clone());

    for path in ["/admin/webhooks", "/admin/maintenance", "/admin/plugins"] {
        let denied = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header(header::COOKIE, member_cookie.as_str())
                    .body(Body::empty())
                    .expect("req member"),
            )
            .await
            .expect("res member");
        assert_eq!(denied.status(), StatusCode::FORBIDDEN, "path {path}");

        let ok = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header(header::COOKIE, admin_cookie.as_str())
                    .body(Body::empty())
                    .expect("req admin"),
            )
            .await
            .expect("res admin");
        assert_eq!(ok.status(), StatusCode::OK, "path {path}");
    }

    let metrics = render_prometheus_metrics(&state).await;
    assert!(metrics.contains("boardwright_http_requests_total"));
    assert!(metrics.contains("boardwright_db_pool_connections"));
    assert!(metrics.contains("boardwright_jobs_queue{status=\"pending\"}"));
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn activity_panel_updates_immediately_after_topic_and_reply_creation(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "General", "general", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Feedback",
        "feedback",
        "Live activity check",
        1,
        true,
    )
    .await
    .expect("board");
    let (_alice, alice_cookie) = seed_user(&pool, "alice_act", REGISTERED_GROUP_ID).await;

    let state = AppState::build(
        make_cfg(tmp.path().to_path_buf(), false),
        pool.clone(),
        None,
        true,
    )
    .expect("state");
    let app = build_router(state);

    // Fetch CSRF token from new-topic form.
    let form_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}/new-topic", board.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(form_res.status(), StatusCode::OK);
    let form_html = body_text(form_res).await;
    let marker = r#"name="_csrf" value=""#;
    let start = form_html.find(marker).expect("csrf marker") + marker.len();
    let end = form_html[start..].find('"').expect("csrf end") + start;
    let csrf = form_html[start..end].to_string();

    // Post a new topic via HTTP; activity rollup must refresh immediately without manual trigger.
    let create_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/boards/{}/new-topic", board.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={csrf}&title=Live+Activity+Test&body_format=markdown&body_raw=First+post+body"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(create_res.status(), StatusCode::SEE_OTHER);

    let after_topic = ActivityRepo::load_panel_summary(&pool, &[board.id], 14)
        .await
        .expect("summary after topic");
    assert_eq!(after_topic.total_topics, 1);
    assert_eq!(after_topic.total_posts, 1);
    assert_eq!(after_topic.avg_active_users, 1);

    let topic_id: i64 = sqlx::query_scalar("SELECT id FROM topics ORDER BY id DESC LIMIT 1")
        .fetch_one(&pool)
        .await
        .expect("topic id");

    // Post a reply via HTTP; activity rollup must increment immediately.
    let reply_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/topics/{topic_id}/reply"))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={csrf}&body_format=markdown&body_raw=Second+post+body"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(reply_res.status(), StatusCode::SEE_OTHER);

    let after_reply = ActivityRepo::load_panel_summary(&pool, &[board.id], 14)
        .await
        .expect("summary after reply");
    assert_eq!(after_reply.total_topics, 1);
    assert_eq!(after_reply.total_posts, 2);
}
