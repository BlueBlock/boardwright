//! Regression and hardening tests for MiniJinja template nullable rendering,
//! HTML form edge cases, cross-user IDOR enforcement, and multi-theme / zero-CDN invariants.

use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GroupId, PasswordScheme, REGISTERED_GROUP_ID,
};
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::pm::{CreatePmInput, PmRepo};
use bw_db::settings::SettingsRepo;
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

const ADMIN_GROUP_ID: GroupId = GroupId(1);
const SESSION_COOKIE_NAME: &str = "__Host-bw_session";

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

async fn seed_user_with_session(
    pool: &PgPool,
    username: &str,
    group_id: GroupId,
) -> (bw_db::users::UserRecord, String, String) {
    let pw = Zeroizing::new("edge-test-pass-123".to_string());
    let hash = hash_password(&pw, Argon2Config::default()).expect("hash");
    let user = UserRepo::create_user(
        pool,
        NewUserInput {
            username: username.to_string(),
            display_name: format!("User {username}"),
            email: format!("{username}@example.invalid"),
            password_hash: hash,
            password_scheme: PasswordScheme::Argon2id,
            status: AccountStatus::Active,
            primary_group_id: group_id,
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("create user");

    let raw_token = format!("tok-{username}-session-edge-case");
    let csrf_secret = [11u8; 32];
    UserRepo::create_session(
        pool,
        &sha256_bytes(&raw_token),
        user.user_id(),
        &csrf_secret,
        false,
        false,
        None,
        "test-agent",
        chrono::Utc::now() + chrono::Duration::hours(24),
        chrono::Utc::now() + chrono::Duration::days(90),
    )
    .await
    .expect("create session");

    let csrf_token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(csrf_secret);
    (
        user,
        format!("{SESSION_COOKIE_NAME}={raw_token}"),
        csrf_token,
    )
}

async fn get_html(app: &axum::Router, uri: &str, cookie: &str) -> (StatusCode, String) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .expect("req");
    let res = app.clone().oneshot(req).await.expect("resp");
    let status = res.status();
    let bytes = res.into_body().collect().await.expect("collect").to_bytes();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

async fn post_form(
    app: &axum::Router,
    uri: &str,
    cookie: &str,
    form_body: &str,
) -> (StatusCode, String) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::ORIGIN, "https://community.example.com")
        .body(Body::from(form_body.to_string()))
        .expect("req");
    let res = app.clone().oneshot(req).await.expect("resp");
    let status = res.status();
    let bytes = res.into_body().collect().await.expect("collect").to_bytes();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn nullable_fields_never_render_literal_none_across_user_mod_and_admin_pages(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cfg = make_cfg(tmp.path().to_path_buf());
    let state = AppState::build(cfg, pool.clone(), None, true).expect("state");
    let app = build_router(state);

    let (admin, admin_cookie, _) =
        seed_user_with_session(&pool, "admin_null", ADMIN_GROUP_ID).await;
    let (_member, member_cookie, _) =
        seed_user_with_session(&pool, "member_null", REGISTERED_GROUP_ID).await;

    let cat = ForumRepo::create_category(&pool, "Sparse Cat", "sparse-cat", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Sparse Board",
        "sparse-board",
        "",
        1,
        true,
    )
    .await
    .expect("board");

    let (topic, _post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Sparse Topic".to_string(),
            slug: "sparse-topic".to_string(),
            body_raw: "Hello sparse world".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    // Sweep user-facing pages with member account (where avatar_url, custom_title, signature, etc. are NULL)
    let member_pages = [
        "/",
        &format!("/boards/{}-sparse-board", board.id),
        &format!("/topics/{}-sparse-topic", topic.id),
        &format!("/boards/{}/new-topic", board.id),
        "/settings/profile",
        "/settings/account",
        "/settings/preferences",
        "/settings/sessions",
        "/messages",
        "/messages/new",
        "/members",
        "/recent",
        "/search",
        "/unread",
        "/notifications",
    ];
    for uri in member_pages {
        let (status, html) = get_html(&app, uri, &member_cookie).await;
        assert_eq!(status, StatusCode::OK, "GET {uri} failed");
        assert!(
            !html.contains(r#"value="None""#),
            "GET {uri} leaked literal value=\"None\""
        );
        assert!(
            !html.contains(">None</textarea>"),
            "GET {uri} leaked literal >None</textarea>"
        );
    }

    // Sweep moderator & admin pages where optional columns (reason, notes, target, url) can be NULL
    let staff_pages = [
        "/mod",
        "/mod/approval",
        "/mod/reports",
        "/mod/warnings",
        "/mod/bans",
        "/mod/audit",
        "/admin",
        "/admin/settings",
        "/admin/boards",
        "/admin/permissions",
        "/admin/users",
        "/admin/fields",
        "/admin/themes",
        "/admin/plugins",
        "/admin/webhooks",
        "/admin/maintenance",
        "/admin/announcements",
    ];
    for uri in staff_pages {
        let (status, html) = get_html(&app, uri, &admin_cookie).await;
        assert_eq!(status, StatusCode::OK, "GET {uri} failed");
        assert!(
            !html.contains(r#"value="None""#),
            "GET {uri} leaked literal value=\"None\""
        );
        assert!(
            !html.contains(">None</textarea>"),
            "GET {uri} leaked literal >None</textarea>"
        );
    }
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn blank_optional_form_fields_and_cross_user_idor_are_handled_safely(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cfg = make_cfg(tmp.path().to_path_buf());
    let state = AppState::build(cfg, pool.clone(), None, true).expect("state");
    let app = build_router(state);

    let (admin, admin_cookie, admin_csrf) =
        seed_user_with_session(&pool, "admin_form", ADMIN_GROUP_ID).await;
    let (alice, alice_cookie, alice_csrf) =
        seed_user_with_session(&pool, "alice_idor", REGISTERED_GROUP_ID).await;
    let (_bob, bob_cookie, bob_csrf) =
        seed_user_with_session(&pool, "bob_idor", REGISTERED_GROUP_ID).await;

    // 1. Blank optional fields in /settings/profile succeed without 422
    let (st, _) = post_form(
        &app,
        "/settings/profile",
        &alice_cookie,
        &format!(
            "_csrf={alice_csrf}&custom_title=&avatar_url=&signature_raw=&location=&website_url="
        ),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::SEE_OTHER,
        "empty optional profile fields should save cleanly"
    );

    // 2. Blank optional numeric fields in /admin/boards/create succeed without 422
    let cat = ForumRepo::create_category(&pool, "Form Cat", "form-cat", 1)
        .await
        .expect("cat");
    let (st, _) = post_form(
        &app,
        "/admin/boards/create",
        &admin_cookie,
        &format!(
            "_csrf={admin_csrf}&category_id={}&parent_board_id=&name=Blank+Parent+Board&description=&permission_profile_id=1&sort_order=",
            cat.id
        ),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::SEE_OTHER,
        "blank optional parent_board_id/sort_order should not 422"
    );

    // 3. Cross-user IDOR: Bob cannot edit Alice's post
    let board_id: i64 =
        sqlx::query_scalar("SELECT id FROM boards WHERE slug = 'blank-parent-board'")
            .fetch_one(&pool)
            .await
            .expect("board");
    let (_topic, alice_post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board_id),
            prefix_id: None,
            author_id: alice.user_id(),
            author_name_snapshot: alice.display_name.clone(),
            title: "Alice Private Edit Target".to_string(),
            slug: "alice-target".to_string(),
            body_raw: "Original Alice content".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    let (st, _) = post_form(
        &app,
        &format!("/posts/{}/edit", alice_post.id),
        &bob_cookie,
        &format!("_csrf={bob_csrf}&body_raw=Hacked+by+Bob&edit_reason=idor"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "non-author member must not edit another user's post"
    );

    // 4. Cross-user IDOR: Bob cannot read Alice+Admin private message thread
    let (pm_conv_id, _msg_id, _recips) = PmRepo::create_conversation(
        &pool,
        CreatePmInput {
            sender_id: alice.user_id(),
            sender_name_snapshot: &alice.display_name,
            recipient_ids: &[admin.user_id()],
            subject: "Confidential Thread",
            body_raw: "Secret PM text",
            body_format: BodyFormat::Markdown,
            body_html_cache: "<p>Secret PM text</p>",
            ip_addr: None,
        },
    )
    .await
    .expect("pm");

    let (st, body) = get_html(&app, &format!("/messages/{pm_conv_id}"), &bob_cookie).await;
    assert!(
        st == StatusCode::FORBIDDEN || st == StatusCode::NOT_FOUND,
        "outsider Bob must be blocked from PM thread, got {st}"
    );
    assert!(!body.contains("Secret PM text"));

    // 5. Non-admin member cannot access admin or mod panels
    for restricted in [
        "/admin",
        "/admin/users",
        "/admin/settings",
        "/mod",
        "/mod/bans",
    ] {
        let (st, _) = get_html(&app, restricted, &bob_cookie).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "regular member must get 403 on {restricted}"
        );
    }
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn all_built_in_themes_render_cleanly_with_zero_third_party_cdns(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cfg = make_cfg(tmp.path().to_path_buf());
    let state = AppState::build(cfg, pool.clone(), None, true).expect("state");
    let app = build_router(state);

    let (_user, member_cookie, _) =
        seed_user_with_session(&pool, "theme_checker", REGISTERED_GROUP_ID).await;

    for theme_id in ["default", "retro-bbs"] {
        SettingsRepo::set_raw(&pool, "theme_default_id", serde_json::json!(theme_id), None)
            .await
            .expect("set theme");

        for (uri, cookie) in [
            ("/", member_cookie.as_str()),
            ("/login", ""),
            ("/members", member_cookie.as_str()),
            ("/search", member_cookie.as_str()),
        ] {
            let (status, html) = get_html(&app, uri, cookie).await;
            assert_eq!(status, StatusCode::OK, "theme {theme_id} GET {uri} failed");

            let lower = html.to_ascii_lowercase();
            assert!(
                !lower.contains("<script src=\"http://")
                    && !lower.contains("<script src=\"https://"),
                "theme {theme_id} GET {uri} referenced an external script CDN"
            );
            assert!(
                !lower.contains("rel=\"stylesheet\" href=\"http://")
                    && !lower.contains("rel=\"stylesheet\" href=\"https://")
                    && !lower.contains("fonts.googleapis.com")
                    && !lower.contains("cdn.jsdelivr.net")
                    && !lower.contains("unpkg.com")
                    && !lower.contains("cdnjs.cloudflare.com"),
                "theme {theme_id} GET {uri} referenced a third-party CDN"
            );
        }
    }
}
