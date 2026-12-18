//! v1.5.9 Phase 3 Integration & Regression Tests (`BP-055`–`BP-058`):
//! - `BP-055`: RBAC-safe `/sitemap.xml`, dynamic `/robots.txt`, canonical/OG/`DiscussionForumPosting` JSON-LD & Private Forum Mode suppression
//! - `BP-056`: Custom Markdown Pages (`/pages/{slug}`) visibility enforcement + Admin Nav Menu Editor
//! - `BP-057`: Zero-CDN Unicode Emoji Picker toolbar & asset presence
//! - `BP-058`: PM attachments with strict participant + `joined_at_pm_id` fence, Starred/Pinned PMs, Lock conversation

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GroupId, PasswordScheme, REGISTERED_GROUP_ID,
};
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::pool::run_plugin_migrations;
use bw_db::users::{NewUserInput, UserRepo};
use bw_web::auth_middleware::sha256_bytes;
use bw_web::config::AppConfig;
use bw_web::router::build_router;
use bw_web::state::AppState;
use sqlx::PgPool;
use tower::ServiceExt as _;
use zeroize::Zeroizing;

const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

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
    let app = build_router(state.clone());
    (state, app, tmp)
}

async fn seed_user(
    pool: &PgPool,
    username: &str,
    group: GroupId,
) -> (bw_db::users::UserRecord, String, String) {
    let hash = hash_password(
        &Zeroizing::new("Phase3Pass123!".to_string()),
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
    let raw_tok = format!("tok-p3-{username}");
    let csrf_secret = [66_u8; 32];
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

async fn upload_png(app: &axum::Router, cookie: &str, csrf: &str, name: &str) -> i64 {
    let boundary = "----BwP3PmAttach";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(TINY_PNG);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/composer/attachments")
                .header(header::COOKIE, cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header("x-csrf-token", csrf)
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::CREATED);
    let json: serde_json::Value = serde_json::from_str(&body_str(res).await).expect("json");
    json["id"].as_i64().expect("att id")
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn bp055_bp056_bp057_seo_custom_pages_nav_and_emoji_picker(pool: PgPool) {
    let (state, app, _tmp) = setup_env(&pool).await;
    let (admin, admin_cookie, admin_csrf) = seed_user(&pool, "seoadmin", GroupId(1)).await;
    let (_member, member_cookie, _member_csrf) =
        seed_user(&pool, "seomember", REGISTERED_GROUP_ID).await;

    let cat = ForumRepo::create_category(&pool, "Main", "main", 1)
        .await
        .expect("cat");
    let pub_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Public Board",
        "public-board",
        "Public description",
        1,
        true,
    )
    .await
    .expect("pub board");
    // Staff-only profile (id=3 in seed or create a restricted profile)
    let priv_profile_id: i64 = sqlx::query_scalar(
        "INSERT INTO permission_profiles (name, is_system) VALUES ('Private Staff Only', FALSE) RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("profile");
    sqlx::query(
        "INSERT INTO board_permissions (profile_id, group_id, permission_key, effect)
         VALUES ($1, 1, 'board.view', 'allow'), ($1, $2, 'board.view', 'deny')",
    )
    .bind(priv_profile_id)
    .bind(bw_core::types::GUEST_GROUP_ID.0)
    .execute(&pool)
    .await
    .expect("perm");
    let priv_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        priv_profile_id,
        "Secret Staff Board",
        "secret-staff",
        "Secret",
        2,
        true,
    )
    .await
    .expect("priv board");

    let (pub_topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Public SEO Topic".to_string(),
            slug: "public-seo-topic".to_string(),
            body_raw: "Hello SEO world!".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            prefix_id: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("pub topic");
    let (_priv_topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(priv_board.id),
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Top Secret Topic".to_string(),
            slug: "top-secret-topic".to_string(),
            body_raw: "Do not leak!".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            prefix_id: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("priv topic");

    // 1. BP-055: Public /robots.txt, /sitemap.xml, and topic JSON-LD
    let robots_pub = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/robots.txt")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(robots_pub.status(), StatusCode::OK);
    let robots_txt = body_str(robots_pub).await;
    assert!(robots_txt.contains("Sitemap: https://community.example.com/sitemap.xml"));
    assert!(robots_txt.contains("Disallow: /admin"));

    let sm_pub = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/sitemap.xml")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(sm_pub.status(), StatusCode::OK);
    let sm_xml = body_str(sm_pub).await;
    assert!(sm_xml.contains("public-seo-topic"));
    assert!(
        !sm_xml.contains("top-secret-topic"),
        "private board topic must NEVER appear in sitemap.xml"
    );

    let topic_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-public-seo-topic", pub_topic.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(topic_res.status(), StatusCode::OK);
    let topic_html = body_str(topic_res).await;
    assert!(topic_html.contains("<link rel=\"canonical\""));
    assert!(topic_html.contains("DiscussionForumPosting"));
    assert!(topic_html.contains("og:title"));
    // BP-057: Emoji picker script & toolbar button present on topic reply composer (when logged in)
    assert!(topic_html.contains("emoji-data.js"));

    // Private Forum Mode: /robots.txt => Disallow: /, /sitemap.xml => 404, JSON-LD suppressed
    state.allow_guest_access.store(false, Ordering::Relaxed);
    let robots_priv = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/robots.txt")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(
        body_str(robots_priv).await.trim(),
        "User-agent: *\nDisallow: /"
    );

    let sm_priv = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/sitemap.xml")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(sm_priv.status(), StatusCode::NOT_FOUND);

    let topic_priv = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-public-seo-topic", pub_topic.id))
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let topic_priv_html = body_str(topic_priv).await;
    assert!(!topic_priv_html.contains("DiscussionForumPosting"));
    assert!(topic_priv_html.contains("data-bw-emoji-toggle"));
    state.allow_guest_access.store(true, Ordering::Relaxed);

    // 2. BP-056: Custom Pages (public, members_only, staff_only) & Nav Menu Editor
    for (slug, title, vis, pin_h) in [
        ("rules", "Forum Rules", "public", "1"),
        ("member-faq", "Member FAQ", "members_only", ""),
        ("staff-handbook", "Staff Handbook", "staff_only", ""),
    ] {
        let mut form = format!(
            "_csrf={admin_csrf}&slug={slug}&title={title}&body_raw=%23+{title}&visibility={vis}&sort_order=1&pin_footer=1"
        );
        if !pin_h.is_empty() {
            form.push_str("&pin_header=1");
        }
        let r = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/admin/pages/create")
                    .header(header::COOKIE, &admin_cookie)
                    .header(header::ORIGIN, "https://community.example.com")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(form))
                    .expect("req"),
            )
            .await
            .expect("res");
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
    }

    // Update nav menu: add custom Docs link and hide built-in `members` tab
    let nav_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/nav/update")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&nav_links_text=Docs%7Chttps%3A%2F%2Fdocs.example.org%7Cheader%7Cnewtab&hide_members=1"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(nav_res.status(), StatusCode::SEE_OTHER);

    // Guest sees public /pages/rules + pinned header link + custom Docs link, does NOT see /members nav tab
    let rules_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/pages/rules")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(rules_res.status(), StatusCode::OK);
    let rules_html = body_str(rules_res).await;
    assert!(rules_html.contains("Forum Rules"));
    assert!(rules_html.contains("https://docs.example.org"));
    assert!(!rules_html.contains("href=\"/members\""));

    // Guest blocked from members_only and staff_only
    let guest_mem = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/pages/member-faq")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(guest_mem.status(), StatusCode::SEE_OTHER);

    // Member sees members_only, gets 403 on staff_only
    let mem_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/pages/member-faq")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(mem_ok.status(), StatusCode::OK);

    let mem_staff = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/pages/staff-handbook")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(mem_staff.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn bp058_pm_attachments_fence_starred_pinned_and_lock(pool: PgPool) {
    let (_state, app, _tmp) = setup_env(&pool).await;
    let (_alice, alice_cookie, alice_csrf) =
        seed_user(&pool, "pm_alice", REGISTERED_GROUP_ID).await;
    let (_bob, bob_cookie, bob_csrf) = seed_user(&pool, "pm_bob", REGISTERED_GROUP_ID).await;
    let (_charlie, charlie_cookie, _charlie_csrf) =
        seed_user(&pool, "pm_charlie", REGISTERED_GROUP_ID).await;

    // 1. Alice uploads draft attachment #1 and starts a PM with Bob
    let att1 = upload_png(&app, &alice_cookie, &alice_csrf, "secret1.png").await;
    let new_pm = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/messages/new")
                .header(header::COOKIE, &alice_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&recipients=pm_bob&subject=Private+Files&body_raw=See+attached&attachment_ids={att1}"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(new_pm.status(), StatusCode::SEE_OTHER);
    let loc = new_pm
        .headers()
        .get(header::LOCATION)
        .expect("loc")
        .to_str()
        .expect("str")
        .to_string();
    let conv_id: i64 = loc.rsplit('/').next().expect("id").parse().expect("i64");

    // Bob (participant) CAN download att1 (and receives private, no-store Cache-Control)
    let bob_dl = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/attachments/{att1}"))
                .header(header::COOKIE, &bob_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(bob_dl.status(), StatusCode::OK);
    assert_eq!(
        bob_dl
            .headers()
            .get(header::CACHE_CONTROL)
            .expect("cc")
            .to_str()
            .expect("str"),
        "private, no-store"
    );

    // Charlie (non-participant) gets 404
    let ch_dl0 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/attachments/{att1}"))
                .header(header::COOKIE, &charlie_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(ch_dl0.status(), StatusCode::NOT_FOUND);

    // 2. Alice adds Charlie AFTER message #1 -> strict `joined_at_pm_id` fence still blocks att1!
    let add_ch = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/messages/{conv_id}/participants"))
                .header(header::COOKIE, &alice_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&username=pm_charlie"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(add_ch.status(), StatusCode::SEE_OTHER);

    let ch_dl_fenced = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/attachments/{att1}"))
                .header(header::COOKIE, &charlie_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(
        ch_dl_fenced.status(),
        StatusCode::NOT_FOUND,
        "late-joined participant must NEVER access pre-join PM attachments"
    );

    // Alice replies with att2 -> Charlie CAN download att2!
    let att2 = upload_png(&app, &alice_cookie, &alice_csrf, "afterjoin.png").await;
    let reply_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/messages/{conv_id}"))
                .header(header::COOKIE, &alice_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&body_raw=Welcome+Charlie&attachment_ids={att2}"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(reply_ok.status(), StatusCode::SEE_OTHER);

    let ch_dl_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/attachments/{att2}"))
                .header(header::COOKIE, &charlie_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(ch_dl_ok.status(), StatusCode::OK);

    // 3. Bob stars & pins the conversation -> shows in `?folder=starred`
    for action in ["star", "pin"] {
        let r = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/messages/{conv_id}/{action}"))
                    .header(header::COOKIE, &bob_cookie)
                    .header(header::ORIGIN, "https://community.example.com")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(format!("_csrf={bob_csrf}&value=1")))
                    .expect("req"),
            )
            .await
            .expect("res");
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
    }
    let starred_list = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/messages?folder=starred")
                .header(header::COOKIE, &bob_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(starred_list.status(), StatusCode::OK);
    let starred_html = body_str(starred_list).await;
    assert!(starred_html.contains("Private Files"));
    assert!(starred_html.contains("Pinned"));

    // 4. Alice (starter) locks conversation -> Bob cannot reply
    let lock_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/messages/{conv_id}/lock"))
                .header(header::COOKIE, &alice_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={alice_csrf}&value=1")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(lock_res.status(), StatusCode::SEE_OTHER);

    let locked_reply = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/messages/{conv_id}"))
                .header(header::COOKIE, &bob_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={bob_csrf}&body_raw=Trying+to+reply"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(locked_reply.status(), StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn bp062_post_share_popover_sse_and_private_notice(pool: PgPool) {
    let (state, app, _tmp) = setup_env(&pool).await;
    let (admin, admin_cookie, _admin_csrf) = seed_user(&pool, "share_admin", GroupId(1)).await;
    let (member, member_cookie, member_csrf) =
        seed_user(&pool, "share_member", REGISTERED_GROUP_ID).await;

    let cat = ForumRepo::create_category(&pool, "Share Cat", "share-cat", 0)
        .await
        .expect("cat");
    let priv_profile_id: i64 = sqlx::query_scalar(
        "INSERT INTO permission_profiles (name, is_system) VALUES ('Share Restricted Profile', FALSE) RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("profile");
    sqlx::query(
        "INSERT INTO board_permissions (profile_id, group_id, permission_key, effect)
         VALUES ($1, 1, 'board.view', 'allow'), ($1, $2, 'board.view', 'deny')",
    )
    .bind(priv_profile_id)
    .bind(bw_core::types::GUEST_GROUP_ID.0)
    .execute(&pool)
    .await
    .expect("perm");

    let pub_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Public Share Board",
        "public-share-board",
        "Guest viewable",
        0,
        true,
    )
    .await
    .expect("pub board");
    let priv_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        priv_profile_id,
        "Restricted Share Board",
        "restricted-share-board",
        "Staff/Members only",
        1,
        true,
    )
    .await
    .expect("priv board");

    let (pub_topic, pub_p1) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: member.user_id(),
            author_name_snapshot: member.display_name.clone(),
            title: "Build [Log] #1".to_string(),
            slug: "build-log-1".to_string(),
            body_raw: "Initial build post".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("pub topic");

    let pub_p2 = ForumRepo::create_reply(
        &pool,
        bw_db::forum::CreateReplyInput {
            topic_id: bw_core::types::TopicId(pub_topic.id),
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            subject: String::new(),
            body_raw: "Live reply post".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("pub reply");

    let (priv_topic, _priv_p1) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(priv_board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Staff Secret Plan".to_string(),
            slug: "staff-secret-plan".to_string(),
            body_raw: "Internal discussion".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("priv topic");

    // 1. Public topic in public forum: Share popover present on desktop + mobile, full canonical URL,
    // Markdown + BBCode forum refs, hidden Web Share button, NO members-only notice.
    let tv_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-build-log-1", pub_topic.id))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(tv_res.status(), StatusCode::OK);
    let tv_html = body_str(tv_res).await;
    let expected_url = format!("https://community.example.com/posts/{}", pub_p1.id);
    assert!(tv_html.contains("bw-share-popover--desktop"));
    assert!(tv_html.contains("bw-share-popover--mobile"));
    assert!(tv_html.contains("bw-icon--share"));
    assert!(tv_html.contains(&format!("value=\"{expected_url}\"")));
    assert!(tv_html.contains(&format!("data-bw-copy-link=\"{expected_url}\"")));
    assert!(tv_html.contains(&format!(
        "data-bw-share-ref-md=\"[Build \\[Log\\] #1 (#1)]({expected_url})\""
    )));
    assert!(tv_html.contains(&format!(
        "data-bw-share-ref-bbcode=\"[url={expected_url}]Build (Log) #1 (#1)[/url]\""
    )));
    assert!(tv_html.contains("data-bw-web-share"));
    assert!(!tv_html.contains("data-bw-share-private"));

    // 2. Retro-BBS theme renders `[Share]` ASCII label instead of SVG.
    sqlx::query(
        "UPDATE users SET theme_id = 'retro-bbs', color_scheme = 'amber-crt' WHERE id = $1",
    )
    .bind(member.id)
    .execute(&pool)
    .await
    .expect("set retro-bbs");
    let retro_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-build-log-1", pub_topic.id))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(retro_res.status(), StatusCode::OK);
    let retro_html = body_str(retro_res).await;
    assert!(retro_html.contains("[Share]"));

    // 3. Restricted board renders the members-only notice inside Share popover.
    let priv_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-staff-secret-plan", priv_topic.id))
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(priv_res.status(), StatusCode::OK);
    let priv_html = body_str(priv_res).await;
    assert!(priv_html.contains("data-bw-share-private"));
    assert!(priv_html.contains("Members-only link"));

    // 4. Live SSE fragment endpoint (/topics/{id}/posts/after/{id}) renders Share popover identically.
    let sse_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/topics/{}/posts/after/{}",
                    pub_topic.id, pub_p1.id
                ))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(sse_res.status(), StatusCode::OK);
    let sse_json: serde_json::Value =
        serde_json::from_str(&body_str(sse_res).await).expect("sse json");
    let sse_html = sse_json["posts_html"].as_str().expect("posts_html");
    let expected_p2_url = format!("https://community.example.com/posts/{}", pub_p2.id);
    assert!(sse_html.contains("data-bw-share-popover"));
    assert!(sse_html.contains(&expected_p2_url));
    assert!(sse_html.contains("data-bw-copy-ref"));
    assert!(!sse_html.contains("data-bw-share-private"));

    // 5. Private Forum Mode turns public board Share popover into members-only notice (both SSR and SSE).
    state.allow_guest_access.store(false, Ordering::Relaxed);
    let pm_tv_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-build-log-1", pub_topic.id))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert!(body_str(pm_tv_res).await.contains("data-bw-share-private"));

    let pm_sse_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/topics/{}/posts/after/{}",
                    pub_topic.id, pub_p1.id
                ))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let pm_sse_json: serde_json::Value =
        serde_json::from_str(&body_str(pm_sse_res).await).expect("pm sse json");
    assert!(
        pm_sse_json["posts_html"]
            .as_str()
            .expect("posts_html")
            .contains("data-bw-share-private")
    );

    // 6. Pasting the generated Markdown Forum Reference into another topic feeds `topic_backlinks`.
    state.allow_guest_access.store(true, Ordering::Relaxed);
    let md_ref = format!("[Build \\[Log\\] #1 (#1)]({expected_url})");
    let encoded_body: String =
        url::form_urlencoded::byte_serialize(format!("Check out {md_ref} for specs.").as_bytes())
            .collect();
    let cross_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/boards/{}/new-topic", pub_board.id))
                .header(header::COOKIE, &member_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={member_csrf}&title=Cross+Reference+Thread&body_format=markdown&body_raw={encoded_body}"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(cross_res.status(), StatusCode::SEE_OTHER);
    let backlink_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM topic_backlinks WHERE target_topic_id = $1")
            .bind(pub_topic.id)
            .fetch_one(&pool)
            .await
            .expect("backlink count");
    assert_eq!(backlink_count, 1);
}
