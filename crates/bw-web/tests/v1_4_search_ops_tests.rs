use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::search::parse_search_query;
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GUEST_GROUP_ID, GroupId, PasswordScheme,
    PostId, REGISTERED_GROUP_ID, TopicId,
};
use bw_db::admin::AdminRepo;
use bw_db::beyond::SolutionRepo;
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::tags::TagRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_db::v14::{AutoLockRepo, SavedSearchRepo};
use bw_web::auth_middleware::sha256_bytes;
use bw_web::config::AppConfig;
use bw_web::router::build_router;
use bw_web::search_backend::build_meili_filter;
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
        "v2:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();
    cfg.security.webhook_encryption_key =
        "v2:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210".to_string();
    cfg
}

async fn seed_user(
    pool: &PgPool,
    username: &str,
    group: GroupId,
) -> (bw_db::users::UserRecord, String, String) {
    let pw = Zeroizing::new("v14-pass-secret-123".to_string());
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
            primary_group_id: group,
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("user");
    let raw_tok = format!("tok-v14-{username}");
    let csrf_secret = [91_u8; 32];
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

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn structured_search_operators_rbac_meili_fallback_and_saved_searches(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Lab", "lab", 1)
        .await
        .expect("cat");
    let pub_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Homelab",
        "homelab",
        "Servers",
        1,
        true,
    )
    .await
    .expect("pub_board");

    let staff_prof = AdminRepo::create_permission_profile(&pool, "Staff Search v14")
        .await
        .expect("prof");
    AdminRepo::set_board_permission(&pool, staff_prof.id, GUEST_GROUP_ID, "board.view", "deny")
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
    let priv_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        staff_prof.id,
        "Secret Search",
        "secret-search",
        "Hidden",
        2,
        true,
    )
    .await
    .expect("priv_board");

    let (admin, _, _) = seed_user(&pool, "admin_s14", GroupId(1)).await;
    let (alice, alice_cookie, alice_csrf) =
        seed_user(&pool, "alice_s14", REGISTERED_GROUP_ID).await;

    let (pub_topic, pub_post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: alice.user_id(),
            author_name_snapshot: alice.display_name.clone(),
            title: "NVMe ZFS Tuning Guide".to_string(),
            slug: "nvme-zfs-tuning-guide".to_string(),
            body_raw: "Detailed guide for nvme zfs arc tuning on Linux.".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("pub_topic");
    TagRepo::sync_topic_tags(&pool, TopicId(pub_topic.id), "zfs, linux")
        .await
        .expect("tags");
    SolutionRepo::set_board_solutions_enabled(&pool, BoardId(pub_board.id), true)
        .await
        .expect("sol enable");
    SolutionRepo::set_topic_solution(&pool, TopicId(pub_topic.id), Some(PostId(pub_post.id)))
        .await
        .expect("sol mark");

    let (_priv_topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(priv_board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "SECRET_NVME_AUDIT".to_string(),
            slug: "secret-nvme-audit".to_string(),
            body_raw: "Confidential nvme zfs notes.".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("priv_topic");

    // Configure an unreachable Meilisearch URL to also verify transparent PostgreSQL fallback!
    let mut cfg = make_cfg(tmp.path().to_path_buf());
    cfg.search.backend = "meilisearch".to_string();
    cfg.search.meilisearch_url = "http://127.0.0.1:1".to_string();

    let state = AppState::build(cfg, pool.clone(), None, true).expect("state");
    let app = build_router(state);

    // 1. Verify Meilisearch RBAC filter builder enforces board_id IN [...] + operators
    let parsed = parse_search_query("author:alice_s14 board:homelab tag:zfs is:solved nvme");
    let mf = build_meili_filter(&[BoardId(pub_board.id)], &parsed);
    assert!(mf.contains(&format!("board_id IN [{}]", pub_board.id)));
    assert!(mf.contains("author_username = \"alice_s14\""));
    assert!(mf.contains("tags = \"zfs\""));
    assert!(mf.contains("is_solved = true"));

    // 2. Structured search executes cleanly (falling back to PG FTS), returning public solved hit only
    let q_enc: String = url::form_urlencoded::byte_serialize(
        b"author:alice_s14 board:homelab tag:zfs is:solved nvme",
    )
    .collect();
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/search?q={q_enc}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);
    let html = body_text(res).await;
    assert!(html.contains("NVMe ZFS Tuning Guide"));
    assert!(!html.contains("SECRET_NVME_AUDIT"));

    // 3. Saved Search create, render on /search, and delete
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/search/save")
                .header(header::COOKIE, &alice_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&label=My+ZFS+Guides&query_text=tag%3Azfs+is%3Asolved"
                )))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);

    let saved = SavedSearchRepo::list_for_user(&pool, alice.user_id())
        .await
        .expect("saved");
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].label, "My ZFS Guides");

    let search_html = body_text(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/search")
                    .header(header::COOKIE, &alice_cookie)
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp"),
    )
    .await;
    assert!(search_html.contains("My ZFS Guides"));

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/search/saved/{}/delete", saved[0].id))
                .header(header::COOKIE, &alice_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={alice_csrf}")))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert!(
        SavedSearchRepo::list_for_user(&pool, alice.user_id())
            .await
            .expect("after del")
            .is_empty()
    );
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn announcements_board_templates_and_scheduled_auto_lock(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Support", "support", 1)
        .await
        .expect("cat");
    let b1 = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Bug Reports",
        "bug-reports",
        "Report bugs",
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
        "Off Topic",
        "off-topic",
        "Chat",
        2,
        true,
    )
    .await
    .expect("b2");

    let (admin, admin_cookie, admin_csrf) = seed_user(&pool, "admin_ops14", GroupId(1)).await;
    let (_member, member_cookie, _) = seed_user(&pool, "member_ops14", REGISTERED_GROUP_ID).await;

    let (topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(b1.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Timed Event Thread".to_string(),
            slug: "timed-event-thread".to_string(),
            body_raw: "Auto lock test".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 1. Admin publishes Global announcement + Board-1-only announcement
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/announcements/create")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&board_id=0&title=GLOBAL_MAINT_NOTICE&body_md=Planned+upgrade&variant=warning&duration_hours=24"
                )))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/announcements/create")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&board_id={}&title=BUG_BOARD_RULES&body_md=Include+logs&variant=info&duration_hours=0",
                    b1.id
                )))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);

    let idx_html = body_text(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp"),
    )
    .await;
    assert!(idx_html.contains("GLOBAL_MAINT_NOTICE"));
    assert!(!idx_html.contains("BUG_BOARD_RULES"));

    let b1_html = body_text(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/boards/{}-{}", b1.id, b1.slug))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp"),
    )
    .await;
    assert!(b1_html.contains("GLOBAL_MAINT_NOTICE"));
    assert!(b1_html.contains("BUG_BOARD_RULES"));

    let b2_html = body_text(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/boards/{}-{}", b2.id, b2.slug))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp"),
    )
    .await;
    assert!(b2_html.contains("GLOBAL_MAINT_NOTICE"));
    assert!(!b2_html.contains("BUG_BOARD_RULES"));

    // 2. Board Topic Template pre-populates New Topic composer
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/admin/boards/{}/template", b1.id))
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&topic_template=Steps+to+Reproduce%3A"
                )))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);

    let composer_html = body_text(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/boards/{}/new-topic", b1.id))
                    .header(header::COOKIE, &member_cookie)
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp"),
    )
    .await;
    assert!(composer_html.contains("Steps to Reproduce:"));

    // 3. Scheduled Topic Auto-Lock locks due topics automatically
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/topics/{}/auto-lock", topic.id))
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={admin_csrf}&auto_lock_hours=1")))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);

    // Backdate auto_lock_at into the past and run worker sweep
    sqlx::query("UPDATE topics SET auto_lock_at = NOW() - INTERVAL '5 minutes' WHERE id = $1")
        .bind(topic.id)
        .execute(&pool)
        .await
        .expect("backdate");
    let locked_count = AutoLockRepo::lock_due_topics(&pool)
        .await
        .expect("lock due");
    assert_eq!(locked_count, 1);

    let updated = ForumRepo::get_topic(&pool, TopicId(topic.id))
        .await
        .expect("get topic")
        .expect("exists");
    assert!(updated.is_locked);
}
