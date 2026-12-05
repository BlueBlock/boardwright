use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GroupId, PasswordScheme, REGISTERED_GROUP_ID,
};
use bw_db::admin::AdminRepo;
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::settings::SettingsRepo;
use bw_db::social::PrefixRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_web::auth_middleware::sha256_bytes;
use bw_web::config::AppConfig;
use bw_web::router::build_router;
use bw_web::state::AppState;
use http_body_util::BodyExt as _;
use sqlx::PgPool;
use tempfile::TempDir;
use tower::ServiceExt as _;
use zeroize::Zeroizing;

fn make_cfg(data_dir: PathBuf) -> AppConfig {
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
    cfg
}

async fn seed_user(
    pool: &PgPool,
    username: &str,
    primary_group_id: GroupId,
) -> (bw_db::users::UserRecord, String, String) {
    let pw = Zeroizing::new("forum-test-pass-123".to_string());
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
    let raw_tok = format!("tok-{username}");
    let csrf_secret = [15u8; 32];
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
    use base64::Engine as _;
    let csrf = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(csrf_secret);
    (user, format!("__Host-bw_session={raw_tok}"), csrf)
}

async fn body_text(res: axum::response::Response) -> String {
    String::from_utf8(
        res.into_body()
            .collect()
            .await
            .expect("collect")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8")
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn user_ignore_post_stub_quote_collapse_and_recent_filtering(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "General", "general", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Lounge",
        "lounge",
        "",
        1,
        true,
    )
    .await
    .expect("board");

    let (alice, alice_cookie, alice_csrf) = seed_user(&pool, "alice", REGISTERED_GROUP_ID).await;
    let (bob, _bob_cookie, _bob_csrf) = seed_user(&pool, "bob", REGISTERED_GROUP_ID).await;
    let (_charlie, charlie_cookie, charlie_csrf) =
        seed_user(&pool, "charlie", REGISTERED_GROUP_ID).await;

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // Bob creates a topic with BBCode, then Alice posts a BBCode quote attributing Bob
    let (topic, _op) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: bob.user_id(),
            author_name_snapshot: bob.display_name.clone(),
            title: "Debate Topic".to_string(),
            slug: "debate-topic".to_string(),
            body_raw: "Bob original message".to_string(),
            body_format: BodyFormat::SmfBbcode,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    let quote_reply = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/topics/{}/reply", topic.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&body_format=smf_bbcode&body_raw=%5Bquote+author%3Dbob%5DBob+quoted+secret%5B%2Fquote%5D+Alice+commentary"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(quote_reply.status(), StatusCode::SEE_OTHER);

    // Charlie ignores Bob
    let ign = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/users/{}/ignore", bob.id))
                .header(header::COOKIE, charlie_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={charlie_csrf}")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(ign.status(), StatusCode::SEE_OTHER);

    // Charlie views topic -> Bob's post is collapsed stub AND Alice's quote of Bob is collapsed
    let tview = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-debate-topic", topic.id))
                .header(header::COOKIE, charlie_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let html = body_text(tview).await;
    assert!(html.contains("bw-ignored-post"));
    assert!(html.contains("bw-ignored-quote"));
    assert!(html.contains("Alice commentary"));

    // `/recent` hides Bob's posts for Charlie
    let rec = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/recent")
                .header(header::COOKIE, charlie_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let rec_html = body_text(rec).await;
    assert!(!rec_html.contains("Bob original message"));
    assert!(rec_html.contains("Alice commentary"));
    let _ = alice.id;
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn topic_prefixes_filter_require_prefix_and_board_isolation(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Tech", "tech", 1)
        .await
        .expect("cat");
    let b1 = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Help",
        "help",
        "",
        1,
        true,
    )
    .await
    .expect("b1");
    let b2 = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Chat",
        "chat",
        "",
        2,
        true,
    )
    .await
    .expect("b2");

    let solved = PrefixRepo::create_prefix(&pool, "Solved", "solved", "", Some("#22aa55"), 1)
        .await
        .expect("prefix");
    PrefixRepo::set_board_prefixes(&pool, BoardId(b1.id), &[solved.id])
        .await
        .expect("assign");
    sqlx::query("UPDATE boards SET require_prefix = TRUE WHERE id = $1")
        .bind(b1.id)
        .execute(&pool)
        .await
        .expect("req");

    let (_alice, alice_cookie, alice_csrf) = seed_user(&pool, "alice", REGISTERED_GROUP_ID).await;
    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 1. Missing required prefix in b1 -> 400
    let missing = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/boards/{}/new-topic", b1.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&title=NoPrefix&body_raw=Missing+prefix"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(missing.status(), StatusCode::BAD_REQUEST);

    // 2. Using b1 prefix inside b2 (unassigned) -> 400
    let cross = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/boards/{}/new-topic", b2.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&prefix_id={}&title=Cross&body_raw=Body",
                    solved.id
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(cross.status(), StatusCode::BAD_REQUEST);

    // 3. Valid prefixed topic in b1 succeeds & renders in filtered board view
    let ok_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/boards/{}/new-topic", b1.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&prefix_id={}&title=Fixed+Issue&body_raw=All+done",
                    solved.id
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(ok_res.status(), StatusCode::SEE_OTHER);

    let board_filtered = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}-help?prefix={}", b1.id, solved.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let html = body_text(board_filtered).await;
    assert!(html.contains("[Solved]"));
    assert!(html.contains("Fixed Issue"));
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn watch_mute_notifications_and_private_board_mention_isolation(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Cat", "cat", 1)
        .await
        .expect("cat");
    let staff_prof = AdminRepo::create_permission_profile(&pool, "StaffBoard")
        .await
        .expect("prof");
    let priv_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        staff_prof.id,
        "Staff Room",
        "staff-room",
        "",
        1,
        true,
    )
    .await
    .expect("priv");
    let pub_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Open",
        "open",
        "",
        2,
        true,
    )
    .await
    .expect("pub");

    let (_admin, admin_cookie, admin_csrf) = seed_user(&pool, "admin", GroupId(1)).await;
    let (bob, bob_cookie, bob_csrf) = seed_user(&pool, "bob", REGISTERED_GROUP_ID).await;

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 1. Admin mentions @bob inside Staff Room (bob has NO access) -> bob must receive 0 notifications
    let priv_topic = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/boards/{}/new-topic", priv_board.id))
                .header(header::COOKIE, admin_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&title=Secret+Thread&body_raw=Hey+%40bob+check+this"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(priv_topic.status(), StatusCode::SEE_OTHER);

    let bob_notif_cnt: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM notifications WHERE user_id = $1")
            .bind(bob.id)
            .fetch_one(&pool)
            .await
            .expect("cnt");
    assert_eq!(bob_notif_cnt, 0);

    // 2. Bob watches Open board -> Admin creates topic -> Bob receives notification, then Bob hides topic
    let watch_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/boards/{}/watch", pub_board.id))
                .header(header::COOKIE, bob_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={bob_csrf}")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(watch_res.status(), StatusCode::SEE_OTHER);

    let pub_topic = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/boards/{}/new-topic", pub_board.id))
                .header(header::COOKIE, admin_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&title=Watched+Topic&body_raw=Public+news"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(pub_topic.status(), StatusCode::SEE_OTHER);
    let tid: i64 = sqlx::query_scalar("SELECT id FROM topics WHERE title = 'Watched Topic'")
        .fetch_one(&pool)
        .await
        .expect("tid");

    let notif_list = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/notifications")
                .header(header::COOKIE, bob_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert!(
        body_text(notif_list)
            .await
            .contains("new_topic_in_watched_board")
    );

    // Hide topic -> excluded from default board view, included with ?show_hidden=1
    let hide_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/topics/{tid}/watch"))
                .header(header::COOKIE, bob_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={bob_csrf}&mode=hide")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(hide_res.status(), StatusCode::SEE_OTHER);

    let bview = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}-open", pub_board.id))
                .header(header::COOKIE, bob_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert!(!body_text(bview).await.contains("Watched Topic"));
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn rss_atom_feeds_public_filtering_and_private_mode_tokens(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Cat", "cat", 1)
        .await
        .expect("cat");
    let pub_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Public",
        "public",
        "",
        1,
        true,
    )
    .await
    .expect("pub");
    let priv_prof = AdminRepo::create_permission_profile(&pool, "PrivateOnly")
        .await
        .expect("prof");
    let priv_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        priv_prof.id,
        "Private",
        "private",
        "",
        2,
        true,
    )
    .await
    .expect("priv");

    let (admin, _admin_cookie, _admin_csrf) = seed_user(&pool, "admin", GroupId(1)).await;
    let (_alice, alice_cookie, alice_csrf) = seed_user(&pool, "alice", REGISTERED_GROUP_ID).await;

    ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: "admin".to_string(),
            title: "Public Announcement".to_string(),
            slug: "public-announcement".to_string(),
            body_raw: "Hello public".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("pub topic");
    ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(priv_board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: "admin".to_string(),
            title: "Classified Thread".to_string(),
            slug: "classified-thread".to_string(),
            body_raw: "Top secret".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("priv topic");

    // 1. Public mode: guest /feed includes Public Announcement, excludes Classified Thread
    let pub_state =
        AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true).expect("s");
    let pub_app = build_router(pub_state);
    let atom_res = pub_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/feed")
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(atom_res.status(), StatusCode::OK);
    let atom_xml = body_text(atom_res).await;
    assert!(atom_xml.contains("Public Announcement"));
    assert!(!atom_xml.contains("Classified Thread"));

    let rss_res = pub_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/feed?format=rss")
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(rss_res.status(), StatusCode::OK);
    assert!(body_text(rss_res).await.contains("<rss version=\"2.0\">"));

    // 2. Private-forum mode: unauthenticated /feed -> 401; valid rotated token -> 200; revoked -> 401
    SettingsRepo::set_raw(
        &pool,
        "site.allow_guest_access",
        serde_json::json!(false),
        None,
    )
    .await
    .expect("setting");
    let priv_state = AppState::build(
        make_cfg(tmp.path().to_path_buf()),
        pool.clone(),
        None,
        false,
    )
    .expect("s");
    let priv_app = build_router(priv_state);

    let guest_priv = priv_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/feed")
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(guest_priv.status(), StatusCode::UNAUTHORIZED);

    let rot = priv_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/account")
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&action=rotate_feed_token"
                )))
                .expect("r"),
        )
        .await
        .expect("res");
    let rot_html = body_text(rot).await;
    let marker = "?token=";
    let start = rot_html.find(marker).expect("token shown") + marker.len();
    let end = rot_html[start..].find('<').expect("end") + start;
    let feed_token = &rot_html[start..end];

    let tok_ok = priv_app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/feed?token={feed_token}"))
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(tok_ok.status(), StatusCode::OK);
    let tok_xml = body_text(tok_ok).await;
    assert!(tok_xml.contains("Public Announcement"));
    assert!(!tok_xml.contains("Classified Thread"));

    // Revoke token -> 401
    let rev = priv_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/account")
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&action=revoke_feed_token"
                )))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(rev.status(), StatusCode::OK);

    let tok_revoked = priv_app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/feed?token={feed_token}"))
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(tok_revoked.status(), StatusCode::UNAUTHORIZED);
}
