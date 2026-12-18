//! Optional Plugin Ecosystem — Phase 1 Integration & Regression Tests
//! (`PLG-001` RSS/Atom Importer, `PLG-002` Bluesky Cross-Poster, `PLG-006` Sponsor Slots).

use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::routing::{get, post};
use base64::Engine as _;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GUEST_GROUP_ID, GroupId, PasswordScheme,
    REGISTERED_GROUP_ID, TopicId,
};
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::jobs::JobsRepo;
use bw_db::pool::run_plugin_migrations;
use bw_db::settings::SettingsRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_plugins::bluesky::BlueskyRepo;
use bw_plugins::rss_importer::RssImporterRepo;
use bw_plugins::sponsors::SponsorsRepo;
use bw_web::auth_middleware::sha256_bytes;
use bw_web::config::AppConfig;
use bw_web::mailer::SmtpMailer;
use bw_web::router::build_router;
use bw_web::state::AppState;
use bw_web::worker::{execute_claimed_job, execute_scheduled_task_key};
use sqlx::PgPool;
use tokio::net::TcpListener;
use tower::ServiceExt as _;
use zeroize::Zeroizing;

async fn setup_env(pool: &PgPool) -> (AppState, Router, tempfile::TempDir) {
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
    let state = AppState::build(cfg, pool.clone(), None, true).expect("state");
    state.allow_guest_access.store(true, Ordering::Relaxed);
    let app = build_router(state.clone());
    (state, app, tmp)
}

async fn seed_user(
    pool: &PgPool,
    username: &str,
    group: GroupId,
) -> (bw_db::users::UserRecord, String, String) {
    let hash = hash_password(
        &Zeroizing::new("PluginTestPass123!".to_string()),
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
    let raw_tok = format!("tok-plg1-{username}");
    let csrf_secret = [77_u8; 32];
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

async fn start_mock_rss_server(xml_body: &'static str) -> String {
    let router = Router::new().route(
        "/feed.xml",
        get(move || async move {
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/rss+xml; charset=utf-8")],
                xml_body,
            )
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}/feed.xml")
}

async fn start_mock_atproto_server(
    received: Arc<Mutex<Vec<serde_json::Value>>>,
    saw_auth: Arc<AtomicBool>,
) -> String {
    let rec_clone = Arc::clone(&received);
    let auth_clone = Arc::clone(&saw_auth);
    let router = Router::new()
        .route(
            "/xrpc/com.atproto.server.createSession",
            post(|Json(body): Json<serde_json::Value>| async move {
                let id = body
                    .get("identifier")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let pw = body.get("password").and_then(|v| v.as_str()).unwrap_or("");
                if id == "community.bsky.social" && pw == "test-app-pw-9999" {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "did": "did:plc:mockcommunity123",
                            "accessJwt": "mock-jwt-token-xyz"
                        })),
                    )
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(serde_json::json!({ "error": "AuthenticationRequired" })),
                    )
                }
            }),
        )
        .route(
            "/xrpc/com.atproto.repo.createRecord",
            post(
                move |headers: axum::http::HeaderMap, Json(body): Json<serde_json::Value>| {
                    let rec = Arc::clone(&rec_clone);
                    let auth_flag = Arc::clone(&auth_clone);
                    async move {
                        if headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            == Some("Bearer mock-jwt-token-xyz")
                        {
                            auth_flag.store(true, Ordering::Relaxed);
                        }
                        rec.lock().expect("lock").push(body);
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "uri": "at://did:plc:mockcommunity123/app.bsky.feed.post/3ktest123"
                            })),
                        )
                    }
                },
            ),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

#[sqlx::test(migrations = "../bw-db/migrations")]
async fn plg_001_rss_importer_ssrf_dedup_sanitization_and_schedule(pool: PgPool) {
    let (state, app, _tmp) = setup_env(&pool).await;
    let (_admin, admin_cookie, admin_csrf) = seed_user(&pool, "rssadmin", GroupId(1)).await;
    let cat = ForumRepo::create_category(&pool, "News", "news", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Announcements",
        "announcements",
        "News feed board",
        1,
        true,
    )
    .await
    .expect("board");

    // Disabled by default
    assert!(!state.is_plugin_enabled("rss_importer").await);

    // Scheduled task cleanly skips when plugin is disabled
    let skip_msg = execute_scheduled_task_key(&state, "rss_importer_poll")
        .await
        .expect("schedule no-op");
    assert!(skip_msg.contains("disabled"));

    // SSRF guard blocks loopback URLs when allow_loopback_outbound_for_tests is false
    let mock_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
    <rss version="2.0"><channel><title>Upstream</title>
      <item>
        <title>Security Patch 1.2</title>
        <link>https://releases.example.com/1-2</link>
        <guid>rel-1-2</guid>
        <description><![CDATA[<p>Fixes bugs.</p><script>alert("xss")</script>]]></description>
      </item>
    </channel></rss>"#;
    let feed_url = start_mock_rss_server(mock_xml).await;

    let form_body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_csrf", &admin_csrf)
        .append_pair("name", "Upstream Releases")
        .append_pair("feed_url", &feed_url)
        .append_pair("board_id", &board.id.to_string())
        .finish();
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/plugins/rss-importer/feeds/create")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(form_body.clone()))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(
        res.status(),
        StatusCode::BAD_REQUEST,
        "SSRF must block loopback feed URL"
    );

    // Allow loopback for real mock server E2E test
    state
        .allow_loopback_outbound_for_tests
        .store(true, Ordering::Relaxed);

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/plugins/rss-importer/feeds/create")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(form_body))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);

    // Enable plugin via /admin/plugins/rss_importer/toggle
    let toggle_body = format!("_csrf={admin_csrf}");
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/plugins/rss_importer/toggle")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(toggle_body.clone()))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert!(state.is_plugin_enabled("rss_importer").await);

    // Execute scheduled poll task -> imports 1 topic
    let poll_msg = execute_scheduled_task_key(&state, "rss_importer_poll")
        .await
        .expect("poll");
    assert!(poll_msg.contains("imported 1 topic(s)"), "got: {poll_msg}");

    let feeds = RssImporterRepo::list_feeds(&pool).await.expect("feeds");
    assert_eq!(feeds.len(), 1);
    assert_eq!(feeds[0].items_imported_total, 1);

    // Verify topic created and <script> stripped by ammonia
    let rendered_html: String = sqlx::query_scalar(
        "SELECT body_html_cache FROM posts WHERE board_id = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(board.id)
    .fetch_one(&pool)
    .await
    .expect("post html");
    assert!(rendered_html.contains("Fixes bugs."));
    assert!(!rendered_html.contains("<script>"));

    // Polling again immediately via Poll Now skips duplicate GUID (0 new topics)
    let poll_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/admin/plugins/rss-importer/feeds/{}/poll",
                    feeds[0].id
                ))
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={admin_csrf}")))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(poll_res.status(), StatusCode::SEE_OTHER);
    let topic_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM topics WHERE board_id = $1")
        .bind(board.id)
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(
        topic_count, 1,
        "GUID deduplication must prevent duplicate topics"
    );

    // Non-destructive toggle off preserves configured feeds
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/plugins/rss_importer/toggle")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(toggle_body))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert!(!state.is_plugin_enabled("rss_importer").await);
    assert_eq!(
        RssImporterRepo::list_feeds(&pool)
            .await
            .expect("feeds")
            .len(),
        1
    );
}

#[sqlx::test(migrations = "../bw-db/migrations")]
async fn plg_002_bluesky_crosspost_encrypts_secret_and_enforces_privacy_boundaries(pool: PgPool) {
    let (state, app, _tmp) = setup_env(&pool).await;
    let (admin, admin_cookie, admin_csrf) = seed_user(&pool, "bskyadmin", GroupId(1)).await;

    let cat = ForumRepo::create_category(&pool, "General", "general", 1)
        .await
        .expect("cat");
    let public_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Public Square",
        "public-square",
        "Open to guests",
        1,
        true,
    )
    .await
    .expect("public board");

    // Create a restricted profile that denies guests `board.view`
    let restricted_profile_id: i64 = sqlx::query_scalar(
        "INSERT INTO permission_profiles (name) VALUES ('staff_only') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("profile");
    sqlx::query(
        "INSERT INTO board_permissions (profile_id, group_id, permission_key, effect)
         VALUES ($1, $2, 'board.view', 'deny'), ($1, $3, 'board.view', 'allow')
         ON CONFLICT (profile_id, group_id, permission_key) DO UPDATE SET effect = EXCLUDED.effect",
    )
    .bind(restricted_profile_id)
    .bind(GUEST_GROUP_ID.0)
    .bind(REGISTERED_GROUP_ID.0)
    .execute(&pool)
    .await
    .expect("set perms");

    let private_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        restricted_profile_id,
        "Staff Lounge",
        "staff-lounge",
        "Members only",
        2,
        true,
    )
    .await
    .expect("private board");

    // Disabled by default
    assert!(!state.is_plugin_enabled("bluesky_crosspost").await);

    let received = Arc::new(Mutex::new(Vec::new()));
    let saw_auth = Arc::new(AtomicBool::new(false));
    let pds_url = start_mock_atproto_server(Arc::clone(&received), Arc::clone(&saw_auth)).await;

    state
        .allow_loopback_outbound_for_tests
        .store(true, Ordering::Relaxed);

    // Enable plugin
    SettingsRepo::set_raw(
        &pool,
        "plugin.bluesky_crosspost.enabled",
        serde_json::json!(true),
        Some(admin.user_id()),
    )
    .await
    .expect("enable");

    // Save config via admin POST (attempting to include both public + private boards)
    let cfg_body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_csrf", &admin_csrf)
        .append_pair("pds_url", &pds_url)
        .append_pair("handle", "community.bsky.social")
        .append_pair("app_password", "test-app-pw-9999")
        .append_pair("include_excerpt", "1")
        .append_pair("max_excerpt_chars", "160")
        .append_pair("board_ids", &public_board.id.to_string())
        .append_pair("board_ids", &private_board.id.to_string())
        .finish();
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/plugins/bluesky/config/save")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(cfg_body))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);

    // Verify encrypted password stored (not plaintext) and private board stripped from allowlist
    let stored = BlueskyRepo::load_config(&pool).await.expect("cfg");
    assert!(stored.has_password());
    assert_ne!(stored.app_password_enc, b"test-app-pw-9999");
    assert!(stored.enabled_board_ids.contains(&public_board.id));
    assert!(
        !stored.enabled_board_ids.contains(&private_board.id),
        "restricted board must never be persisted in crosspost allowlist"
    );

    // Verify admin page NEVER echoes plaintext app password
    let page_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin/plugins/bluesky")
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(page_res.status(), StatusCode::OK);
    let page_html = body_str(page_res).await;
    assert!(!page_html.contains("test-app-pw-9999"));
    assert!(page_html.contains("stored encrypted"));

    // Create a public topic via HTTP POST -> should enqueue and deliver to mock ATProto PDS
    let topic_form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_csrf", &admin_csrf)
        .append_pair("title", "Public Launch Announcement")
        .append_pair("body_raw", "Welcome everyone to our self-hosted forum!")
        .finish();
    let create_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/boards/{}/new-topic", public_board.id))
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(topic_form))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(create_res.status(), StatusCode::SEE_OTHER);

    // Claim and run the background job
    let mailer = SmtpMailer::new(state.config.smtp.clone());
    let mut ran_bsky = false;
    while let Some(job) = JobsRepo::claim_next(&pool, "test-worker")
        .await
        .expect("claim")
    {
        if job.kind == "bluesky.crosspost" {
            ran_bsky = true;
        }
        execute_claimed_job(&state, &mailer, job).await;
    }
    assert!(ran_bsky, "expected bluesky.crosspost job to be enqueued");
    assert!(saw_auth.load(Ordering::Relaxed));
    {
        let recs = received.lock().expect("lock");
        assert_eq!(recs.len(), 1);
        let text = recs[0]["record"]["text"].as_str().unwrap_or("");
        assert!(text.contains("Public Launch Announcement"));
        assert!(text.contains("https://community.example.com/topics/"));
    }

    // Now test Private Forum Mode hard block: even if a job is manually executed, it MUST skip!
    SettingsRepo::set_raw(
        &pool,
        "site.allow_guest_access",
        serde_json::json!(false),
        Some(admin.user_id()),
    )
    .await
    .expect("private mode");
    state.allow_guest_access.store(false, Ordering::Relaxed);
    state.invalidate_metadata_cache();

    let (secret_topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(public_board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Private Mode Topic".to_string(),
            slug: "private-mode-topic".to_string(),
            body_raw: "Top secret members-only discussion".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    bw_web::plugin_ecosystem_handlers::execute_bluesky_crosspost_job(
        &state,
        TopicId(secret_topic.id),
        BoardId(public_board.id),
        "Private Mode Topic",
        "Top secret",
        "https://community.example.com/topics/999",
    )
    .await
    .expect("must skip cleanly");

    assert_eq!(
        received.lock().expect("lock").len(),
        1,
        "Private Forum Mode must strictly block ATProto delivery"
    );
    let deliveries = BlueskyRepo::list_recent_deliveries(&pool, 10)
        .await
        .expect("deliveries");
    assert!(
        deliveries
            .iter()
            .any(|d| d.topic_id == secret_topic.id && d.status == "skipped")
    );
}

#[sqlx::test(migrations = "../bw-db/migrations")]
async fn plg_006_sponsors_slots_exemptions_counters_and_disabled_gating(pool: PgPool) {
    let (state, app, _tmp) = setup_env(&pool).await;
    let (admin, admin_cookie, _admin_csrf) = seed_user(&pool, "spadmin", GroupId(1)).await;
    let (_member, member_cookie, _member_csrf) =
        seed_user(&pool, "spmember", REGISTERED_GROUP_ID).await;

    let cat = ForumRepo::create_category(&pool, "Tech", "tech", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Hardware",
        "hardware",
        "Build logs",
        1,
        true,
    )
    .await
    .expect("board");
    let (topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Build Log 1".to_string(),
            slug: "build-log-1".to_string(),
            body_raw: "First post content".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    // Create a header banner exempting Admins (group 1) and a between_posts banner
    let header_banner = SponsorsRepo::create_banner(
        &pool,
        bw_plugins::sponsors::NewSponsorBannerInput {
            title: "Self-Hosted Sponsor".to_string().as_str(),
            slot_key: "header",
            body_text: "Zero tracking community sponsor",
            cta_label: "Visit",
            target_url: "https://sponsor.example.org/community",
            image_blob_key: None,
            image_mime: None,
            alt_text: "",
            exempt_group_ids: &[1], // Hide for Admins
            track_counters: true,
            sort_order: 0,
        },
    )
    .await
    .expect("header banner");
    let _between_banner = SponsorsRepo::create_banner(
        &pool,
        bw_plugins::sponsors::NewSponsorBannerInput {
            title: "In-Thread Partner",
            slot_key: "between_posts",
            body_text: "Between posts card",
            cta_label: "Check out",
            target_url: "/pages/about",
            image_blob_key: None,
            image_mime: None,
            alt_text: "",
            exempt_group_ids: &[1],
            track_counters: true,
            sort_order: 0,
        },
    )
    .await
    .expect("between banner");

    // Disabled by default: banner must NOT render and /plugins/sponsors/go/{id} returns 404
    assert!(!state.is_plugin_enabled("sponsors").await);
    let go_disabled = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/plugins/sponsors/go/{}", header_banner.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(go_disabled.status(), StatusCode::NOT_FOUND);

    let home_disabled = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert!(
        !body_str(home_disabled)
            .await
            .contains("Self-Hosted Sponsor")
    );

    // Enable sponsors plugin
    SettingsRepo::set_raw(
        &pool,
        "plugin.sponsors.enabled",
        serde_json::json!(true),
        Some(admin.user_id()),
    )
    .await
    .expect("enable sponsors");

    // Regular member sees header banner on `/` and between_posts banner on topic view
    let member_home = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    let member_home_html = body_str(member_home).await;
    assert!(member_home_html.contains("Self-Hosted Sponsor"));
    assert!(member_home_html.contains(&format!("/plugins/sponsors/go/{}", header_banner.id)));

    let member_topic = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-build-log-1", topic.id))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    let member_topic_html = body_str(member_topic).await;
    assert!(member_topic_html.contains("In-Thread Partner"));

    // Admin (exempt group 1) does NOT see the banner
    let admin_home = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert!(
        !body_str(admin_home).await.contains("Self-Hosted Sponsor"),
        "exempt group must not see sponsor banner"
    );

    // Click redirect increments local click counter and redirects to target URL
    let click_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/plugins/sponsors/go/{}", header_banner.id))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(click_res.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        click_res
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("https://sponsor.example.org/community")
    );

    let updated = SponsorsRepo::get_by_id(&pool, header_banner.id)
        .await
        .expect("get")
        .expect("exists");
    assert!(updated.impression_count >= 1);
    assert_eq!(updated.click_count, 1);

    // Private Forum Mode blocks guest click redirect
    state.allow_guest_access.store(false, Ordering::Relaxed);
    let guest_click = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/plugins/sponsors/go/{}", header_banner.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert!(
        matches!(
            guest_click.status(),
            StatusCode::FOUND | StatusCode::SEE_OTHER
        ),
        "expected redirect to login in Private Forum Mode, got {}",
        guest_click.status()
    );
    let loc = guest_click
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        loc.starts_with("/login"),
        "expected /login redirect, got {loc}"
    );
}
