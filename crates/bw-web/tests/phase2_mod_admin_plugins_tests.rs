use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GroupId, PasswordScheme, PostId,
    REGISTERED_GROUP_ID,
};
use bw_db::admin::AdminRepo;
use bw_db::forum::{CreateReplyInput, CreateTopicInput, ForumRepo};
use bw_db::pool::run_plugin_migrations;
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
    let csrf_secret = [21u8; 32];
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
async fn full_moderation_suite_and_merged_topic_301_and_bans(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Cat", "cat", 1)
        .await
        .expect("cat");
    let b1 = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Main",
        "main",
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
        "Dest",
        "dest",
        "",
        2,
        true,
    )
    .await
    .expect("b2");

    let (alice, alice_cookie, alice_csrf) = seed_user(&pool, "alice", REGISTERED_GROUP_ID).await;
    let (_gmod, mod_cookie, mod_csrf) = seed_user(&pool, "globalmod", GroupId(2)).await;
    let (_admin, admin_cookie, admin_csrf) = seed_user(&pool, "admin", GroupId(1)).await;

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // Regular member blocked from /mod
    let denied = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/mod")
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    // Seed two topics + replies
    let (t1, p1) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(b1.id),
            prefix_id: None,
            author_id: alice.user_id(),
            author_name_snapshot: "alice".to_string(),
            title: "Topic One".to_string(),
            slug: "topic-one".to_string(),
            body_raw: "Line A\nLine B".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("t1");
    let p2 = ForumRepo::create_reply(
        &pool,
        CreateReplyInput {
            topic_id: bw_core::types::TopicId(t1.id),
            author_id: alice.user_id(),
            author_name_snapshot: "alice".to_string(),
            subject: "Re".to_string(),
            body_raw: "Reply to split".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("p2");

    let (t2, _t2p1) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(b2.id),
            prefix_id: None,
            author_id: alice.user_id(),
            author_name_snapshot: "alice".to_string(),
            title: "Merge Target".to_string(),
            slug: "merge-target".to_string(),
            body_raw: "Target OP".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("t2");

    // 1. Edit p1 outside grace window and verify revision line diff UI
    ForumRepo::edit_post(
        &pool,
        PostId(p1.id),
        alice.user_id(),
        "alice",
        None,
        "Line A\nLine C",
        "typo",
        0,
        "english",
    )
    .await
    .expect("edit");
    let rev_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/posts/{}/revisions", p1.id))
                .header(header::COOKIE, mod_cookie.as_str())
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    let rev_html = body_text(rev_res).await;
    assert!(rev_html.contains("- Line B"));
    assert!(rev_html.contains("+ Line C"));

    // 2. Lock, Sticky, Split t1 (splitting p2 into new topic), then Merge new topic into t2
    for action in ["lock", "sticky"] {
        let r = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/mod/topics/{}/{action}", t1.id))
                    .header(header::COOKIE, mod_cookie.as_str())
                    .header(header::ORIGIN, "https://community.example.com")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(format!("_csrf={mod_csrf}")))
                    .expect("r"),
            )
            .await
            .expect("res");
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
    }

    let split_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/mod/topics/{}/split", t1.id))
                .header(header::COOKIE, mod_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={mod_csrf}&post_ids={}&new_title=Split+Off+Thread",
                    p2.id
                )))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(split_res.status(), StatusCode::SEE_OTHER);
    let split_tid: i64 =
        sqlx::query_scalar("SELECT id FROM topics WHERE title = 'Split Off Thread'")
            .fetch_one(&pool)
            .await
            .expect("split tid");

    let merge_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/mod/topics/{split_tid}/merge"))
                .header(header::COOKIE, mod_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={mod_csrf}&target_topic_id={}",
                    t2.id
                )))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(merge_res.status(), StatusCode::SEE_OTHER);

    // Fetching merged old topic URL returns 301 Moved Permanently to t2
    let redir = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{split_tid}"))
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(redir.status(), StatusCode::MOVED_PERMANENTLY);

    // 3. Topic reply ban blocks Alice from replying
    let rban = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/mod/topics/{}/reply-bans", t2.id))
                .header(header::COOKIE, mod_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={mod_csrf}&username=alice&reason=Cooldown"
                )))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(rban.status(), StatusCode::SEE_OTHER);
    let blocked_reply = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/topics/{}/reply", t2.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={alice_csrf}&body_raw=Blocked")))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(blocked_reply.status(), StatusCode::FORBIDDEN);

    // 4. Soft delete & restore post, Report + Comment + Resolve, Issue Warning, Full Ban (revokes session)
    let soft_del = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/mod/posts/{}/delete", p2.id))
                .header(header::COOKIE, mod_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={mod_csrf}&reason=off-topic")))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(soft_del.status(), StatusCode::SEE_OTHER);

    let restore = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/mod/posts/{}/restore", p2.id))
                .header(header::COOKIE, mod_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={mod_csrf}")))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(restore.status(), StatusCode::SEE_OTHER);

    let warn_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mod/warnings")
                .header(header::COOKIE, mod_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={mod_csrf}&username=alice&points=2&reason=Rule+check"
                )))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(warn_res.status(), StatusCode::SEE_OTHER);

    // Full ban immediately revokes Alice's DB session
    let ban_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mod/bans")
                .header(header::COOKIE, mod_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={mod_csrf}&scope=full&username=alice&reason=Banned+in+test"
                )))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(ban_res.status(), StatusCode::SEE_OTHER);

    let alice_sessions = UserRepo::list_user_sessions(&pool, alice.user_id())
        .await
        .expect("sess");
    assert!(alice_sessions.is_empty());

    // Admin hard-purges t1 and checks /mod/audit shows actions
    let purge = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/mod/topics/{}/purge", t1.id))
                .header(header::COOKIE, admin_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={admin_csrf}")))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(purge.status(), StatusCode::SEE_OTHER);

    let audit_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/mod/audit")
                .header(header::COOKIE, mod_cookie.as_str())
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    let audit_html = body_text(audit_res).await;
    assert!(audit_html.contains("topic.merge"));
    assert!(audit_html.contains("ban.create"));
    assert!(audit_html.contains("topic.purge"));
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn admin_ui_isolation_permissions_preview_and_theme_hot_reload(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Cat", "cat", 1)
        .await
        .expect("cat");
    let b1 = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Main",
        "main",
        "",
        1,
        true,
    )
    .await
    .expect("b1");

    let (alice, alice_cookie, _alice_csrf) = seed_user(&pool, "alice", REGISTERED_GROUP_ID).await;
    let (_admin, admin_cookie, admin_csrf) = seed_user(&pool, "admin", GroupId(1)).await;

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 1. Non-admin receives 403
    let non_admin = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin")
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(non_admin.status(), StatusCode::FORBIDDEN);

    // 2. Admin routes strictly isolate to default theme even with ?preview_theme=retro-bbs
    let admin_page = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin?preview_theme=retro-bbs")
                .header(header::COOKIE, admin_cookie.as_str())
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(admin_page.status(), StatusCode::OK);
    assert!(
        body_text(admin_page)
            .await
            .contains("data-theme-id=\"default\"")
    );

    // 3. Test Effective Permissions preview includes plugin permission (`bookmarks.use`)
    let perm_preview = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/admin/permissions?test_group_id=0&test_board_id={}",
                    b1.id
                ))
                .header(header::COOKIE, admin_cookie.as_str())
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(perm_preview.status(), StatusCode::OK);
    assert!(body_text(perm_preview).await.contains("bookmarks.use"));

    // 4. Live toggle allow_guest_access = false via /admin/settings immediately gates guests on `/`
    let toggle_priv = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/settings")
                .header(header::COOKIE, admin_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&site_name=PrivateBoard&registration_mode=invite_only&default_post_format=markdown&edit_grace_seconds=180&topics_per_page=25&posts_per_page=20&deletion_mode=soft_delete"
                )))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(toggle_priv.status(), StatusCode::SEE_OTHER);

    let guest_root = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).expect("r"))
        .await
        .expect("res");
    assert_eq!(guest_root.status(), StatusCode::FOUND);

    // 5. Generate invite, reset user 2FA, hot-reload themes
    let inv_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/invites")
                .header(header::COOKIE, admin_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={admin_csrf}&max_uses=5")))
                .expect("r"),
        )
        .await
        .expect("res");
    assert!(body_text(inv_res).await.contains("inv_"));

    // Emergency admin 2FA reset MUST require admin password confirmation
    let reset_2fa_no_pw = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/admin/users/{}/reset-2fa", alice.id))
                .header(header::COOKIE, admin_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={admin_csrf}")))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(reset_2fa_no_pw.status(), StatusCode::FORBIDDEN);

    // With valid admin password, reset succeeds and revokes all of target user's sessions
    let reset_2fa = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/admin/users/{}/reset-2fa", alice.id))
                .header(header::COOKIE, admin_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&admin_password=forum-test-pass-123"
                )))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(reset_2fa.status(), StatusCode::SEE_OTHER);
    let alice_sessions_after_reset = UserRepo::list_user_sessions(&pool, alice.user_id())
        .await
        .expect("list alice sessions");
    assert!(
        alice_sessions_after_reset.is_empty(),
        "admin 2FA reset must revoke all target user sessions"
    );

    let reload = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/themes/reload")
                .header(header::COOKIE, admin_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={admin_csrf}")))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(reload.status(), StatusCode::SEE_OTHER);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn first_party_plugins_embeds_ssrf_and_bookmarks_rbac_and_migrations(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let reg = bw_plugins::build_first_party_registry(pool.clone());
    // Idempotent plugin migration verification
    run_plugin_migrations(&pool, &reg).await.expect("mig1");
    let applied2 = run_plugin_migrations(&pool, &reg).await.expect("mig2");
    assert_eq!(applied2, 0);

    // 1. SSRF checks in bw-embeds
    for blocked_url in [
        "http://example.com/plain-http",
        "https://127.0.0.1/secret",
        "https://169.254.169.254/latest/meta-data/",
        "https://[::ffff:127.0.0.1]/loopback",
        "https://user:pass@example.com/cred",
    ] {
        let err = bw_plugins::embeds::validate_and_fetch_safe_url(blocked_url)
            .await
            .expect_err("must block SSRF/credentials/http");
        let _ = err;
    }

    let cat = ForumRepo::create_category(&pool, "Cat", "cat", 1)
        .await
        .expect("cat");
    let pub_b = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Media",
        "media",
        "",
        1,
        true,
    )
    .await
    .expect("pub");
    let priv_prof = AdminRepo::create_permission_profile(&pool, "VIP")
        .await
        .expect("prof");
    AdminRepo::set_board_permission(&pool, priv_prof.id, GroupId(1), "board.view", "allow")
        .await
        .expect("grant");
    AdminRepo::set_board_permission(
        &pool,
        priv_prof.id,
        REGISTERED_GROUP_ID,
        "board.view",
        "allow",
    )
    .await
    .expect("grant reg");
    let priv_b = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        priv_prof.id,
        "VIP Room",
        "vip-room",
        "",
        2,
        true,
    )
    .await
    .expect("priv");

    let (alice, alice_cookie, alice_csrf) = seed_user(&pool, "alice", REGISTERED_GROUP_ID).await;
    let (_admin, admin_cookie, admin_csrf) = seed_user(&pool, "admin", GroupId(1)).await;

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 2. YouTube standalone URL renders privacy-enhanced click-to-load card (no external script)
    let yt_topic = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/boards/{}/new-topic", pub_b.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&title=Video+Demo&body_raw=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3DdQw4w9WgXcQ"
                )))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(yt_topic.status(), StatusCode::SEE_OTHER);
    let yt_tid: i64 = sqlx::query_scalar("SELECT id FROM topics WHERE title = 'Video Demo'")
        .fetch_one(&pool)
        .await
        .expect("yt_tid");
    let yt_view = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{yt_tid}-video-demo"))
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    let yt_html = body_text(yt_view).await;
    assert!(yt_html.contains("data-bw-embed=\"youtube\""));
    assert!(yt_html.contains("data-bw-yt-id=\"dQw4w9WgXcQ\""));
    assert!(yt_html.contains("data-bw-embed-host=\"youtube-nocookie.com\""));
    assert!(yt_html.contains("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
    assert!(!yt_html.contains("<iframe"));

    // 3. Alice bookmarks a VIP post, sees it on /plugins/bookmarks & owner profile tab
    let (_vip_t, vip_p) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(priv_b.id),
            prefix_id: None,
            author_id: alice.user_id(),
            author_name_snapshot: "alice".to_string(),
            title: "VIP Bookmark Thread".to_string(),
            slug: "vip-bookmark-thread".to_string(),
            body_raw: "VIP info".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("vip topic");

    let bm_toggle = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/plugins/bookmarks/toggle")
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&post_id={}&note=Remember",
                    vip_p.id
                )))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(bm_toggle.status(), StatusCode::SEE_OTHER);

    let bm_page = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/bookmarks")
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert!(body_text(bm_page).await.contains("VIP Bookmark Thread"));

    // Revoke Alice's access to VIP Room -> bookmarked item disappears automatically!
    AdminRepo::set_board_permission(
        &pool,
        priv_prof.id,
        REGISTERED_GROUP_ID,
        "board.view",
        "deny",
    )
    .await
    .expect("revoke");
    let bm_after_revoke = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/bookmarks")
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert!(
        !body_text(bm_after_revoke)
            .await
            .contains("VIP Bookmark Thread")
    );

    // 4. Admin disables bookmarks plugin -> /plugins/bookmarks returns 404
    let dis = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/plugins/bookmarks/toggle")
                .header(header::COOKIE, admin_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={admin_csrf}")))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(dis.status(), StatusCode::SEE_OTHER);

    let bm_disabled = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/bookmarks")
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(bm_disabled.status(), StatusCode::NOT_FOUND);
}
