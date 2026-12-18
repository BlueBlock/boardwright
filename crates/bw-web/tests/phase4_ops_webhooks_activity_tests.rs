use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, to_bytes};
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

    // Privacy-first default (BP-044): hide_stats_from_guests is true out of the box,
    // redirecting unauthenticated /plugins/activity to /login.
    let hidden_res = app
        .clone()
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

    // Explicitly disabling hide_stats_from_guests lets guests view /plugins/activity with only Public Lounge.
    SettingsRepo::set_raw(&pool, "site.hide_stats_from_guests", json!(false), None)
        .await
        .expect("set hide_stats false");
    let res = app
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

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn online_presence_who_guest_display_modes_and_hide_online_privacy(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let (admin, admin_cookie) = seed_user(&pool, "admin_online", GroupId(1)).await;
    let (stealth, stealth_cookie) = seed_user(&pool, "stealth_online", REGISTERED_GROUP_ID).await;
    let (alice, alice_cookie) = seed_user(&pool, "alice_online", REGISTERED_GROUP_ID).await;
    let (bot, bot_cookie) = seed_user(&pool, "bot_online", REGISTERED_GROUP_ID).await;

    // Mark stealth as hide_online=TRUE and bot as is_bot=TRUE.
    sqlx::query("UPDATE users SET hide_online = TRUE WHERE id = $1")
        .bind(stealth.id)
        .execute(&pool)
        .await
        .expect("set stealth hide_online");
    sqlx::query("UPDATE users SET is_bot = TRUE WHERE id = $1")
        .bind(bot.id)
        .execute(&pool)
        .await
        .expect("set bot flag");

    let cat = ForumRepo::create_category(&pool, "Presence", "presence", 1)
        .await
        .expect("cat");
    let pub_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Public Square",
        "public-square",
        "",
        1,
        true,
    )
    .await
    .expect("pub board");
    let staff_prof = AdminRepo::create_permission_profile(&pool, "Staff Presence Only")
        .await
        .expect("staff prof");
    AdminRepo::set_board_permission(&pool, staff_prof.id, GroupId(-1), "board.view", "deny")
        .await
        .expect("deny guest");
    AdminRepo::set_board_permission(
        &pool,
        staff_prof.id,
        REGISTERED_GROUP_ID,
        "board.view",
        "deny",
    )
    .await
    .expect("deny reg");
    let secret_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        staff_prof.id,
        "Vault Room",
        "vault-room",
        "",
        2,
        true,
    )
    .await
    .expect("secret board");

    let (topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: alice.user_id(),
            author_name_snapshot: alice.display_name.clone(),
            title: "Presence Thread".to_string(),
            slug: "presence-thread".to_string(),
            body_raw: "Hello online world".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    let state = AppState::build(
        make_cfg(tmp.path().to_path_buf(), false),
        pool.clone(),
        None,
        true,
    )
    .expect("state");
    let app = build_router(state.clone());

    // Simulate visits from alice, stealth (in secret board!), bot, a Googlebot spider, and an unknown guest.
    for (uri, cookie_opt, ua) in [
        ("/", Some(alice_cookie.as_str()), "Mozilla/5.0 Chrome/128.0"),
        (
            &format!("/boards/{}-vault-room", secret_board.id),
            Some(stealth_cookie.as_str()),
            "Mozilla/5.0 Firefox/130.0",
        ),
        ("/", Some(bot_cookie.as_str()), "BoardwrightBot/1.0"),
        (
            "/",
            None,
            "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)",
        ),
        ("/", None, "Mozilla/5.0 Safari/605.1"),
    ] {
        let mut builder = Request::builder().uri(uri).header(header::USER_AGENT, ua);
        if let Some(c) = cookie_opt {
            builder = builder.header(header::COOKIE, c);
        }
        let _ = app
            .clone()
            .oneshot(builder.body(Body::empty()).expect("req"))
            .await
            .expect("res");
    }

    // Also have admin visit secret board so admin's RBAC location can be checked.
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}-vault-room", secret_board.id))
                .header(header::COOKIE, admin_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");

    // 1. Default mode = hide: regular member sees alice & admin, NOT stealth, NOT bot, NOT spiders/guests, NOT Vault Room.
    let idx_alice = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(idx_alice.status(), StatusCode::OK);
    let idx_html = String::from_utf8(
        to_bytes(idx_alice.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec(),
    )
    .expect("utf8");
    assert!(idx_html.contains("Users Online"));
    assert!(idx_html.contains("alice_online"));
    assert!(!idx_html.contains("stealth_online"));
    assert!(!idx_html.contains("bot_online"));
    assert!(!idx_html.contains("Spiders"));
    assert!(idx_html.contains("Most Members Online Ever:"));

    let who_alice = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/who")
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(who_alice.status(), StatusCode::OK);
    let who_alice_html = String::from_utf8(
        to_bytes(who_alice.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec(),
    )
    .expect("utf8");
    assert!(who_alice_html.contains("alice_online"));
    assert!(!who_alice_html.contains("stealth_online"));
    assert!(!who_alice_html.contains("Vault Room"));
    assert!(!who_alice_html.contains("Googlebot"));

    // 2. Admin sees stealth marked Hidden AND sees Vault Room location.
    let who_admin = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/who")
                .header(header::COOKIE, admin_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(who_admin.status(), StatusCode::OK);
    let who_admin_html = String::from_utf8(
        to_bytes(who_admin.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec(),
    )
    .expect("utf8");
    assert!(who_admin_html.contains("stealth_online"));
    assert!(who_admin_html.contains("Hidden"));
    assert!(who_admin_html.contains("Vault Room"));

    // 3. Switch Guest Display Mode to `label` with custom labels and verify Spider + Guest rows appear.
    SettingsRepo::set_raw(
        &pool,
        "presence.guest_display_mode",
        json!("label"),
        Some(admin.user_id()),
    )
    .await
    .expect("set label mode");
    SettingsRepo::set_raw(
        &pool,
        "presence.spider_label",
        json!("Crawlers"),
        Some(admin.user_id()),
    )
    .await
    .expect("set spider label");
    SettingsRepo::set_raw(
        &pool,
        "presence.unknown_label",
        json!("Visitors"),
        Some(admin.user_id()),
    )
    .await
    .expect("set unknown label");
    state.invalidate_metadata_cache();

    let who_labeled = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/who")
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(who_labeled.status(), StatusCode::OK);
    let who_labeled_html = String::from_utf8(
        to_bytes(who_labeled.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec(),
    )
    .expect("utf8");
    assert!(who_labeled_html.contains("Crawlers"));
    assert!(who_labeled_html.contains("Visitors"));
    assert!(who_labeled_html.contains("Googlebot"));

    // 4. Online indicator dot renders on topic view & visible profile, hidden on stealth profile for regular members.
    let topic_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-presence-thread", topic.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let topic_html = String::from_utf8(
        to_bytes(topic_res.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec(),
    )
    .expect("utf8");
    assert!(topic_html.contains("bw-online-dot"));

    let stealth_prof_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/users/{}-stealth_online", stealth.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let stealth_prof_html = String::from_utf8(
        to_bytes(stealth_prof_res.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec(),
    )
    .expect("utf8");
    assert!(!stealth_prof_html.contains("bw-online-dot"));
    assert!(!stealth_prof_html.contains("Last Active:"));

    // 5. Private Forum Mode blocks guests from /who.
    SettingsRepo::set_raw(
        &pool,
        "site.hide_stats_from_guests",
        json!(true),
        Some(admin.user_id()),
    )
    .await
    .expect("hide stats from guests");
    state.invalidate_metadata_cache();
    let guest_who = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/who")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(guest_who.status(), StatusCode::SEE_OTHER);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn activity_statistics_tabs_history_boards_rhythm_sampler_and_admin_csv(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let (admin, admin_cookie) = seed_user(&pool, "admin_stats", GroupId(1)).await;
    let (member, member_cookie) = seed_user(&pool, "member_stats", REGISTERED_GROUP_ID).await;

    let cat = ForumRepo::create_category(&pool, "Stats Cat", "stats-cat", 1)
        .await
        .expect("cat");
    let pub_b = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Open Commons",
        "open-commons",
        "",
        1,
        true,
    )
    .await
    .expect("pub board");
    let restricted_prof = AdminRepo::create_permission_profile(&pool, "Admin Stats Only")
        .await
        .expect("prof");
    AdminRepo::set_board_permission(&pool, restricted_prof.id, GroupId(-1), "board.view", "deny")
        .await
        .expect("deny guest");
    AdminRepo::set_board_permission(
        &pool,
        restricted_prof.id,
        REGISTERED_GROUP_ID,
        "board.view",
        "deny",
    )
    .await
    .expect("deny reg");
    let priv_b = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        restricted_prof.id,
        "Secret Bunker",
        "secret-bunker",
        "",
        2,
        true,
    )
    .await
    .expect("priv board");

    // Seed a current-month topic and a backdated past-month topic on pub_b, plus a restricted topic on priv_b.
    let (_t_now, _p_now) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_b.id),
            prefix_id: None,
            author_id: member.user_id(),
            author_name_snapshot: member.display_name.clone(),
            title: "Current Month Topic".to_string(),
            slug: "current-month-topic".to_string(),
            body_raw: "Fresh post".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic now");

    let (t_old, p_old) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_b.id),
            prefix_id: None,
            author_id: member.user_id(),
            author_name_snapshot: member.display_name.clone(),
            title: "Historical Topic".to_string(),
            slug: "historical-topic".to_string(),
            body_raw: "Past month post".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic old");
    sqlx::query("UPDATE posts SET created_at = NOW() - INTERVAL '95 days' WHERE id = $1")
        .bind(p_old.id)
        .execute(&pool)
        .await
        .expect("backdate post");
    sqlx::query("UPDATE topics SET created_at = NOW() - INTERVAL '95 days' WHERE id = $1")
        .bind(t_old.id)
        .execute(&pool)
        .await
        .expect("backdate topic");

    let _ = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(priv_b.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Restricted Topic".to_string(),
            slug: "restricted-topic".to_string(),
            body_raw: "Classified".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("priv topic");

    let rebuild = ActivityRepo::rebuild_all_history(&pool)
        .await
        .expect("rebuild history");
    assert!(rebuild.monthly_forum_rows >= 2);
    assert!(rebuild.heatmap_rows >= 2);
    let _sample = ActivityRepo::record_sample(&pool, false)
        .await
        .expect("record sample");

    let state = AppState::build(
        make_cfg(tmp.path().to_path_buf(), false),
        pool.clone(),
        None,
        true,
    )
    .expect("state");
    let app = build_router(state);

    // 1. Overview tab renders cleanly with sampler health and excludes restricted board for regular member.
    for (uri, expected_markers) in [
        (
            "/plugins/activity?tab=overview",
            vec!["Overview", "Open Commons", "Sampler health:"],
        ),
        (
            "/plugins/activity?tab=history",
            vec!["All-Time Monthly History", "Frozen", "Live"],
        ),
        (
            "/plugins/activity?tab=boards&range=all",
            vec!["Board Activity Breakdown", "Open Commons"],
        ),
        (
            "/plugins/activity?tab=rhythm",
            vec!["Posting Rhythm Heatmap", "bw-heatmap-table"],
        ),
    ] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header(header::COOKIE, member_cookie.as_str())
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("res");
        assert_eq!(res.status(), StatusCode::OK, "uri={uri}");
        let html = String::from_utf8(
            to_bytes(res.into_body(), usize::MAX)
                .await
                .expect("body")
                .to_vec(),
        )
        .expect("utf8");
        for m in expected_markers {
            assert!(html.contains(m), "expected '{m}' in {uri}");
        }
        assert!(
            !html.contains("Secret Bunker"),
            "restricted board leaked in {uri}"
        );
        assert!(
            !html.contains("Export CSV"),
            "regular member should not see admin CSV button on {uri}"
        );
    }

    // 2. Per-board monthly history enforces strict RBAC.
    let pub_detail = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/plugins/activity/boards/{}", pub_b.id))
                .header(header::COOKIE, member_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(pub_detail.status(), StatusCode::OK);
    let pub_detail_html = String::from_utf8(
        to_bytes(pub_detail.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec(),
    )
    .expect("utf8");
    assert!(pub_detail_html.contains("Open Commons"));
    assert!(pub_detail_html.contains("member_stats"));

    let priv_detail_member = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/plugins/activity/boards/{}", priv_b.id))
                .header(header::COOKIE, member_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(priv_detail_member.status(), StatusCode::NOT_FOUND);

    let priv_detail_admin = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/plugins/activity/boards/{}", priv_b.id))
                .header(header::COOKIE, admin_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(priv_detail_admin.status(), StatusCode::OK);

    // 3. CSV export is strictly admin-only.
    let csv_member = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/activity/export.csv?dataset=history")
                .header(header::COOKIE, member_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(csv_member.status(), StatusCode::FORBIDDEN);

    let csv_guest = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/activity/export.csv?dataset=history")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(csv_guest.status(), StatusCode::SEE_OTHER);

    let csv_admin = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/activity/export.csv?dataset=history")
                .header(header::COOKIE, admin_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(csv_admin.status(), StatusCode::OK);
    assert_eq!(
        csv_admin
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/csv; charset=utf-8")
    );
    let csv_body = String::from_utf8(
        to_bytes(csv_admin.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec(),
    )
    .expect("utf8");
    assert!(csv_body.contains("month,posts,topics,active_authors,peak_members_online"));
    assert!(csv_body.contains(",frozen"));
    assert!(csv_body.contains(",live"));
}
