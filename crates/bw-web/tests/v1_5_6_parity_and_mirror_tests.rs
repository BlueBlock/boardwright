use std::path::PathBuf;
use std::sync::atomic::Ordering;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use bw_core::media::{external_image_blob_key, external_image_url_hash};
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GroupId, PasswordScheme, PostId,
    REGISTERED_GROUP_ID, TopicId,
};
use bw_db::forum::{CreateReplyInput, CreateTopicInput, ForumRepo};
use bw_db::settings::SettingsRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_db::v14::AnnouncementRepo;
use bw_db::v156::ExternalImageCacheRepo;
use bw_web::auth_middleware::sha256_bytes;
use bw_web::config::AppConfig;
use bw_web::router::build_router;
use bw_web::state::AppState;
use bytes::Bytes;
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
        "v2:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();
    cfg.security.webhook_encryption_key =
        "v2:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210".to_string();
    cfg
}

async fn seed_user(
    pool: &PgPool,
    username: &str,
    display_name: &str,
    group: GroupId,
) -> (bw_db::users::UserRecord, String, String) {
    let pw = Zeroizing::new("v156-test-secret-pass-99".to_string());
    let hash = hash_password(&pw, Argon2Config::default()).expect("hash");
    let user = UserRepo::create_user(
        pool,
        NewUserInput {
            username: username.to_string(),
            display_name: display_name.to_string(),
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
    let raw_tok = format!("tok-v156-{username}");
    let csrf_secret = [77_u8; 32];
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

#[sqlx::test(migrations = "../bw-db/migrations")]
async fn announcement_version_token_renders_dynamically(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state.clone());

    let (admin, _, _) = seed_user(&pool, "veradmin", "Version Admin", GroupId(1)).await;
    AnnouncementRepo::create(
        &pool,
        None,
        "Testing {{version}}",
        "<p>Running <strong>Boardwright {{version}}</strong> right now.</p>",
        "info",
        None,
        None,
        Some(admin.user_id()),
    )
    .await
    .expect("create announcement");

    let expected_ver = concat!("v", env!("CARGO_PKG_VERSION"));
    let res = app
        .oneshot(Request::builder().uri("/").body(Body::empty()).expect("ok"))
        .await
        .expect("ok");
    assert_eq!(res.status(), StatusCode::OK);
    let html = body_text(res).await;
    assert!(html.contains(&format!("Testing {expected_ver}")));
    assert!(html.contains(&format!("Boardwright {expected_ver}")));
    assert!(!html.contains("{{version}}"));
}

#[sqlx::test(migrations = "../bw-db/migrations")]
async fn bp019_search_filters_members_directory_and_jump_menu_rbac(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state.clone());

    let (admin, admin_cookie, _) = seed_user(&pool, "z_admin", "Zed Admin", GroupId(1)).await;
    let (member, member_cookie, member_csrf) =
        seed_user(&pool, "a_member", "Alice Member", REGISTERED_GROUP_ID).await;

    let cat = ForumRepo::create_category(&pool, "General", "general", 1)
        .await
        .expect("cat");
    let pub_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Public Garage",
        "public-garage",
        "Open discussion",
        1,
        true,
    )
    .await
    .expect("pub_board");

    let staff_profile_id: i64 = sqlx::query_scalar(
        "INSERT INTO permission_profiles (name) VALUES ('Staff Only Jump Test') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("profile");
    sqlx::query(
        "INSERT INTO board_permissions (profile_id, group_id, permission_key, effect)
         VALUES ($1, 1, 'board.view', 'allow')",
    )
    .bind(staff_profile_id)
    .execute(&pool)
    .await
    .expect("perm");

    let _priv_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        staff_profile_id,
        "Staff Vault",
        "staff-vault",
        "Restricted staff board",
        2,
        true,
    )
    .await
    .expect("priv_board");

    let (t1, _p1) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: member.user_id(),
            author_name_snapshot: member.display_name.clone(),
            title: "Carburetor Tuning Guide".to_string(),
            slug: "carburetor-tuning-guide".to_string(),
            body_raw: "Adjust pilot screws carefully for idle.".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("t1");
    let (_t2, _p2) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Valve Clearance Spec".to_string(),
            slug: "valve-clearance-spec".to_string(),
            body_raw: "This post mentions carburetor in the body only.".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("t2");

    // 1. Search form filters: board + author + title_only + sort
    let res_title = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/search?q=carburetor&board=public-garage&title_only=1&sort=oldest")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_title.status(), StatusCode::OK);
    let search_html = body_text(res_title).await;
    assert!(search_html.contains("Carburetor Tuning Guide"));
    assert!(!search_html.contains("Valve Clearance Spec"));
    // Private board must NOT appear in member's search board dropdown
    assert!(!search_html.contains("Staff Vault"));

    // Author filter without keyword still executes search (has_criteria = true)
    let res_author = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/search?author=z_admin&sort=newest")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_author.status(), StatusCode::OK);
    let author_html = body_text(res_author).await;
    assert!(author_html.contains("Valve Clearance Spec"));
    assert!(!author_html.contains("Carburetor Tuning Guide"));

    // 2. Members directory: filter=staff + sort=name + hide_avatars preference
    let res_staff = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/members?filter=staff&sort=name")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_staff.status(), StatusCode::OK);
    let staff_html = body_text(res_staff).await;
    assert!(staff_html.contains("Zed Admin"));
    assert!(!staff_html.contains("Alice Member"));
    assert!(staff_html.contains("bw-mini-avatar"));

    // Enable hide_avatars for member -> mini avatars suppressed on /members
    let res_pref = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/settings/preferences")
                .header(header::COOKIE, &member_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={member_csrf}&timezone=UTC&default_post_format=markdown&hide_avatars=1"
                )))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_pref.status(), StatusCode::SEE_OTHER);

    let res_noav = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/members?sort=name")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    let noav_html = body_text(res_noav).await;
    assert!(!noav_html.contains("bw-mini-avatar"));

    // 3. Jump-to-Board dropdown RBAC isolation on board_view and topic_view
    let res_b_member = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}-public-garage", pub_board.id))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    let b_member_html = body_text(res_b_member).await;
    assert!(b_member_html.contains("data-bw-jump-board"));
    assert!(b_member_html.contains("Public Garage"));
    assert!(!b_member_html.contains("Staff Vault"));

    let res_t_admin = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-carburetor-tuning-guide", t1.id))
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    let t_admin_html = body_text(res_t_admin).await;
    assert!(t_admin_html.contains("data-bw-jump-board"));
    assert!(t_admin_html.contains("Staff Vault"));
}

#[sqlx::test(migrations = "../bw-db/migrations")]
async fn bp020_inline_quick_edit_bulk_mod_and_posts_per_page(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state.clone());

    let (admin, admin_cookie, admin_csrf) =
        seed_user(&pool, "modboss", "Mod Boss", GroupId(1)).await;
    let (alice, alice_cookie, alice_csrf) =
        seed_user(&pool, "alice_q", "Alice Q", REGISTERED_GROUP_ID).await;
    let (_bob, bob_cookie, _bob_csrf) =
        seed_user(&pool, "bob_q", "Bob Q", REGISTERED_GROUP_ID).await;

    let cat = ForumRepo::create_category(&pool, "Tech", "tech", 1)
        .await
        .expect("cat");
    let board_a = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Board Alpha",
        "board-alpha",
        "",
        1,
        true,
    )
    .await
    .expect("board_a");
    let board_b = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Board Beta",
        "board-beta",
        "",
        2,
        true,
    )
    .await
    .expect("board_b");

    // Create a BBCode topic by Alice + 5 replies (6 total posts)
    let (topic_a, post_a1) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board_a.id),
            prefix_id: None,
            author_id: alice.user_id(),
            author_name_snapshot: alice.display_name.clone(),
            title: "Multi Page Thread".to_string(),
            slug: "multi-page-thread".to_string(),
            body_raw: "[b]Original BBCode OP[/b]".to_string(),
            body_format: BodyFormat::SmfBbcode,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic_a");

    let mut last_post_id = post_a1.id;
    for i in 2..=6 {
        let rep = ForumRepo::create_reply(
            &pool,
            CreateReplyInput {
                topic_id: TopicId(topic_a.id),
                author_id: admin.user_id(),
                author_name_snapshot: admin.display_name.clone(),
                subject: format!("Re: Multi Page Thread #{i}"),
                body_raw: format!("Reply number {i}"),
                body_format: BodyFormat::Markdown,
                is_approved: true,
                ip_addr: None,
                ts_config: "english".to_string(),
            },
        )
        .await
        .expect("reply");
        last_post_id = rep.id;
    }

    // 1. Per-user posts_per_page preference: save via form (15), then set to 5 to verify all 4 paging endpoints
    let res_save_pref = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/settings/preferences")
                .header(header::COOKIE, &alice_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&timezone=UTC&default_post_format=markdown&posts_per_page=15"
                )))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_save_pref.status(), StatusCode::SEE_OTHER);
    let refreshed = UserRepo::find_by_id(&pool, alice.user_id())
        .await
        .expect("find")
        .expect("exists");
    assert_eq!(refreshed.posts_per_page, Some(15));

    // Set to 5 (minimum allowed by DB constraint) so 6 posts span 2 pages
    sqlx::query("UPDATE users SET posts_per_page = 5 WHERE id = $1")
        .bind(alice.id)
        .execute(&pool)
        .await
        .expect("set 5");

    // 1a. /posts/{last_post_id} redirects Alice to ?page=2, Guest to page 1 (no page=2)
    let res_perm_alice = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/posts/{last_post_id}"))
                .header(header::COOKIE, &alice_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_perm_alice.status(), StatusCode::FOUND);
    let loc_alice = res_perm_alice
        .headers()
        .get(header::LOCATION)
        .expect("ok")
        .to_str()
        .expect("ok");
    assert!(
        loc_alice.contains("?page=2#post-"),
        "expected page=2 for Alice, got {loc_alice}"
    );

    let res_perm_guest = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/posts/{last_post_id}"))
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    let loc_guest = res_perm_guest
        .headers()
        .get(header::LOCATION)
        .expect("ok")
        .to_str()
        .expect("ok");
    assert!(!loc_guest.contains("page=2"));

    // 1b. /topics/{id}/unread jumps Alice to page 2 when posts 1..=5 are read
    sqlx::query(
        "INSERT INTO topic_read_state (user_id, topic_id, last_read_post_id)
         VALUES ($1, $2, $3)
         ON CONFLICT (user_id, topic_id) DO UPDATE SET last_read_post_id = EXCLUDED.last_read_post_id",
    )
    .bind(alice.id)
    .bind(topic_a.id)
    .bind(last_post_id - 1)
    .execute(&pool)
    .await
    .expect("read mark");
    let res_unread = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}/unread", topic_a.id))
                .header(header::COOKIE, &alice_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_unread.status(), StatusCode::FOUND);
    let loc_unread = res_unread
        .headers()
        .get(header::LOCATION)
        .expect("ok")
        .to_str()
        .expect("ok");
    assert!(
        loc_unread.contains("?page=2#post-"),
        "expected unread jump to page=2, got {loc_unread}"
    );

    // 1c. board_view shows inline page link "2" for Alice
    let res_board = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}-board-alpha", board_a.id))
                .header(header::COOKIE, &alice_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    let board_html = body_text(res_board).await;
    assert!(board_html.contains("bw-inline-page-link"));
    assert!(board_html.contains("?page=2"));

    // 2. Inline Post Quick-Edit: edit-data + JSON POST preserving body_format + auth rejection
    let res_ed_bob = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/posts/{}/edit-data", post_a1.id))
                .header(header::COOKIE, &bob_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_ed_bob.status(), StatusCode::FORBIDDEN);

    let res_ed_alice = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/posts/{}/edit-data", post_a1.id))
                .header(header::COOKIE, &alice_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_ed_alice.status(), StatusCode::OK);
    let ed_json: serde_json::Value =
        serde_json::from_str(&body_text(res_ed_alice).await).expect("ok");
    assert_eq!(ed_json["body_format"], "smf_bbcode");
    assert_eq!(ed_json["body_raw"], "[b]Original BBCode OP[/b]");

    let res_quick_save = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/posts/{}/edit", post_a1.id))
                .header(header::COOKIE, &alice_cookie)
                .header(header::ACCEPT, "application/json")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&body_raw=%5Bb%5DUpdated%20Inline%20BBCode%5B%2Fb%5D&edit_reason=Quick+typo+fix"
                )))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_quick_save.status(), StatusCode::OK);
    let save_json: serde_json::Value =
        serde_json::from_str(&body_text(res_quick_save).await).expect("ok");
    assert_eq!(save_json["ok"], true);
    assert!(
        save_json["body_html"]
            .as_str()
            .expect("ok")
            .contains("Updated Inline BBCode")
    );
    let post_after = ForumRepo::get_post(&pool, PostId(post_a1.id))
        .await
        .expect("ok")
        .expect("ok");
    assert_eq!(post_after.body_format, "smf_bbcode");

    // 3. Bulk Topic Moderation: RBAC + cross-board ID rejection + lock/audit
    let (topic_b, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board_b.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Topic On Board B".to_string(),
            slug: "topic-on-board-b".to_string(),
            body_raw: "Board B body".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic_b");

    // Regular member rejected
    let res_bulk_mem = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/mod/boards/{}/bulk-topics", board_a.id))
                .header(header::COOKIE, &alice_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&bulk_action=lock&topic_ids={}",
                    topic_a.id
                )))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_bulk_mem.status(), StatusCode::FORBIDDEN);

    // Cross-board topic ID tampering rejected with 403!
    let res_tamper = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/mod/boards/{}/bulk-topics", board_a.id))
                .header(header::COOKIE, &admin_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&bulk_action=lock&topic_ids={}",
                    topic_b.id
                )))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_tamper.status(), StatusCode::FORBIDDEN);
    assert!(
        !ForumRepo::get_topic(&pool, TopicId(topic_b.id))
            .await
            .expect("ok")
            .expect("ok")
            .is_locked
    );

    // Valid bulk lock
    let res_bulk_lock = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/mod/boards/{}/bulk-topics", board_a.id))
                .header(header::COOKIE, &admin_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&bulk_action=lock&topic_ids={}",
                    topic_a.id
                )))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_bulk_lock.status(), StatusCode::SEE_OTHER);
    assert!(
        ForumRepo::get_topic(&pool, TopicId(topic_a.id))
            .await
            .expect("ok")
            .expect("ok")
            .is_locked
    );

    // Locked topic now rejects Alice's quick-edit data request!
    let res_locked_ed = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/posts/{}/edit-data", post_a1.id))
                .header(header::COOKIE, &alice_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_locked_ed.status(), StatusCode::FORBIDDEN);

    // Audit log recorded bulk_lock
    let audit_cnt: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_log WHERE action = 'topic.bulk_lock' AND target_id = $1",
    )
    .bind(topic_a.id)
    .fetch_one(&pool)
    .await
    .expect("audit");
    assert_eq!(audit_cnt, 1);
}

#[sqlx::test(migrations = "../bw-db/migrations")]
async fn bp021_external_image_mirroring_security_private_mode_and_purge(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state.clone());

    let (admin, admin_cookie, admin_csrf) =
        seed_user(&pool, "miradmin", "Mirror Admin", GroupId(1)).await;
    let (_member, member_cookie, _) =
        seed_user(&pool, "mirmem", "Mirror Member", REGISTERED_GROUP_ID).await;

    // Enable mirror_new & set blocked domain
    SettingsRepo::set_raw(
        &pool,
        "media.mirror_external_images",
        serde_json::json!("mirror_new"),
        Some(admin.user_id()),
    )
    .await
    .expect("ok");
    SettingsRepo::set_raw(
        &pool,
        "media.mirror_blocked_domains",
        serde_json::json!("tracker.invalid"),
        Some(admin.user_id()),
    )
    .await
    .expect("ok");

    // 1. SSRF loopback & metadata IP rejection + negative-cache backoff
    let ssrf_url = "http://127.0.0.1/internal-secret.png";
    let ok = bw_web::v156_handlers::mirror_single_external_image(&state, ssrf_url)
        .await
        .expect("ssrf handled");
    assert!(!ok);
    let ssrf_rec = ExternalImageCacheRepo::get_by_hash(&pool, &external_image_url_hash(ssrf_url))
        .await
        .expect("ok")
        .expect("cached failure");
    assert_eq!(ssrf_rec.status, "failed");
    assert!(
        ssrf_rec.failure_reason.contains("SSRF blocked"),
        "expected SSRF blocked reason, got {}",
        ssrf_rec.failure_reason
    );
    assert!(ssrf_rec.next_retry_at.is_some());

    // Blocked domain is skipped without mirroring
    let blocked_ok = bw_web::v156_handlers::mirror_single_external_image(
        &state,
        "https://pixel.tracker.invalid/hit.gif",
    )
    .await
    .expect("blocked domain");
    assert!(!blocked_ok);

    // 2. Seed a verified mirrored GIF blob and confirm non-destructive read-time rewrite
    let ext_url = "https://archive.example.invalid/photos/diagram.gif";
    let url_hash = external_image_url_hash(ext_url);
    let blob_key = external_image_blob_key(&url_hash, "gif");
    let gif_1x1: &[u8] = &[
        0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0xFF, 0xFF,
        0xFF, 0x00, 0x00, 0x00, 0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x02,
        0x02, 0x44, 0x01, 0x00, 0x3B,
    ];
    state
        .blob_store
        .put(&blob_key, Bytes::copy_from_slice(gif_1x1))
        .await
        .expect("put blob");
    ExternalImageCacheRepo::record_ok(
        &pool,
        &url_hash,
        ext_url,
        &blob_key,
        "image/gif",
        gif_1x1.len() as i64,
    )
    .await
    .expect("record ok");

    let cat = ForumRepo::create_category(&pool, "Media", "media", 1)
        .await
        .expect("ok");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Photos",
        "photos",
        "",
        1,
        true,
    )
    .await
    .expect("ok");
    let (topic, post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Diagram Post".to_string(),
            slug: "diagram-post".to_string(),
            body_raw: format!("![Diagram]({ext_url})"),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("ok");
    sqlx::query("UPDATE posts SET body_html_cache = $1 WHERE id = $2")
        .bind(format!(r#"<p><img src="{ext_url}" alt="Diagram"></p>"#))
        .bind(post.id)
        .execute(&pool)
        .await
        .expect("ok");

    // Topic view rewrites <img src> to /media/external/{hash} while posts.body_raw stays untouched!
    let res_topic = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-diagram-post", topic.id))
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_topic.status(), StatusCode::OK);
    let topic_html = body_text(res_topic).await;
    assert!(topic_html.contains(&format!("/media/external/{url_hash}")));
    let raw_in_db: String = sqlx::query_scalar("SELECT body_raw FROM posts WHERE id = $1")
        .bind(post.id)
        .fetch_one(&pool)
        .await
        .expect("ok");
    assert_eq!(raw_in_db, format!("![Diagram]({ext_url})"));

    // 3. Public Mode serving headers
    let res_img_pub = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/media/external/{url_hash}"))
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_img_pub.status(), StatusCode::OK);
    assert_eq!(
        res_img_pub
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .expect("ok"),
        "nosniff"
    );
    assert_eq!(
        res_img_pub
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .expect("ok"),
        "default-src 'none'; sandbox"
    );
    assert!(
        res_img_pub
            .headers()
            .get(header::CACHE_CONTROL)
            .expect("ok")
            .to_str()
            .expect("ok")
            .contains("public")
    );

    // 4. Private Forum Mode: guest gets 302 to /login, member gets private, no-store + Vary: Cookie
    state.allow_guest_access.store(false, Ordering::Relaxed);
    let res_priv_guest = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/media/external/{url_hash}"))
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_priv_guest.status(), StatusCode::FOUND);

    let res_priv_member = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/media/external/{url_hash}"))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_priv_member.status(), StatusCode::OK);
    assert_eq!(
        res_priv_member
            .headers()
            .get(header::CACHE_CONTROL)
            .expect("ok"),
        "private, no-store"
    );
    assert_eq!(
        res_priv_member.headers().get(header::VARY).expect("ok"),
        "Cookie"
    );
    state.allow_guest_access.store(true, Ordering::Relaxed);

    // 5. Admin Purge deletes blob, 404s /media/external/{hash}, and topic_view reverts cleanly
    let res_purge = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/admin/maintenance/purge-external-image")
                .header(header::COOKIE, &admin_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={admin_csrf}&target={url_hash}")))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_purge.status(), StatusCode::SEE_OTHER);

    let res_after_purge = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/media/external/{url_hash}"))
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(res_after_purge.status(), StatusCode::NOT_FOUND);

    let res_topic_reverted = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-diagram-post", topic.id))
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    let reverted_html = body_text(res_topic_reverted).await;
    assert!(reverted_html.contains(ext_url));
    assert!(!reverted_html.contains(&format!("/media/external/{url_hash}")));
}
