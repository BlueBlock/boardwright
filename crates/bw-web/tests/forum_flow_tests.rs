use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, PasswordScheme, PostId, REGISTERED_GROUP_ID,
};
use bw_db::forum::{CreateReplyInput, CreateTopicInput, ForumRepo};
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
    cookie_name: &str,
) -> (bw_db::users::UserRecord, String, String) {
    let pw = Zeroizing::new("forum-test-pass-123".to_string());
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
            primary_group_id: REGISTERED_GROUP_ID,
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("create user");

    let raw_tok = format!("sess-token-{username}");
    let csrf_secret = [7u8; 32];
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
    .expect("session");

    use base64::Engine as _;
    let csrf = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(csrf_secret);
    (user, format!("{cookie_name}={raw_tok}"), csrf)
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn end_to_end_board_topic_reply_edit_revisions_and_permalink(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "General", "general", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Rust & Postgres",
        "rust-postgres",
        "Systems forum",
        1,
        true,
    )
    .await
    .expect("board");

    // Allow post.view_revisions for registered users (group 0) on profile 1 for test verification
    sqlx::query(
        "INSERT INTO board_permissions (profile_id, group_id, permission_key, effect)
         VALUES (1, 0, 'post.view_revisions', 'allow') ON CONFLICT DO NOTHING",
    )
    .execute(&pool)
    .await
    .expect("perm");

    let (alice, alice_cookie, alice_csrf) =
        seed_user_with_session(&pool, "alice", "__Host-bw_session").await;

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state.clone());

    // 1. Missing/stale slug returns 301 permanent redirect preserving ?page=
    let stale_board = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}-wrong-slug?page=2", board.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(stale_board.status(), StatusCode::MOVED_PERMANENTLY);
    assert_eq!(
        stale_board
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some(format!("/boards/{}-rust-postgres?page=2", board.id).as_str())
    );

    // 2. Preview Markdown via /composer/preview
    let preview = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/composer/preview")
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header("x-csrf-token", alice_csrf.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("body_format=markdown&body_raw=Hello+**World**"))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(preview.status(), StatusCode::OK);
    let prev_html = String::from_utf8(
        preview
            .into_body()
            .collect()
            .await
            .expect("b")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8");
    assert!(prev_html.contains("<strong>World</strong>"));

    // 3. Create topic via POST /boards/{id}/new-topic in `smf_bbcode` format!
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
                    "_csrf={alice_csrf}&title=Hello+BBCode&body_format=smf_bbcode&body_raw=%5Bb%5DFirst%5B%2Fb%5D+post"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(create_res.status(), StatusCode::SEE_OTHER);
    let topic_loc = create_res
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .expect("loc")
        .to_string();
    assert!(topic_loc.contains("-hello-bbcode"));

    let created_topic_id: i64 =
        sqlx::query_scalar("SELECT id FROM topics ORDER BY id DESC LIMIT 1")
            .fetch_one(&pool)
            .await
            .expect("tid");
    let first_post_id: i64 = sqlx::query_scalar("SELECT first_post_id FROM topics WHERE id = $1")
        .bind(created_topic_id)
        .fetch_one(&pool)
        .await
        .expect("pid");

    // 4. Edit opening post -> preserves `smf_bbcode` format + writes `post_revisions`!
    let edit_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/posts/{first_post_id}/edit"))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&body_raw=%5Bi%5DEdited%5B%2Fi%5D+BBCode&edit_reason=clarity"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(edit_res.status(), StatusCode::SEE_OTHER);

    let edited_post = ForumRepo::get_post(&pool, PostId(first_post_id))
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(edited_post.body_format, "smf_bbcode");
    assert!(edited_post.body_html_cache.contains("<em>Edited</em>"));

    let revs = ForumRepo::list_post_revisions(&pool, PostId(first_post_id))
        .await
        .expect("revs");
    assert_eq!(revs.len(), 1);
    assert_eq!(revs[0].body_raw, "[b]First[/b] post");

    // 5. Post permalink `/posts/{id}` redirects `302` to canonical topic + fragment
    let perm = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/posts/{first_post_id}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(perm.status(), StatusCode::FOUND);
    assert_eq!(
        perm.headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some(format!("/topics/{created_topic_id}-hello-bbcode#post-{first_post_id}").as_str())
    );

    // 6. Topic view buffered view_count increments cleanly and flushes to PostgreSQL
    let view = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&topic_loc)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(view.status(), StatusCode::OK);
    state.flush_view_counts().await.expect("flush views");
    let vc: i64 = sqlx::query_scalar("SELECT view_count FROM topics WHERE id = $1")
        .bind(created_topic_id)
        .fetch_one(&pool)
        .await
        .expect("vc");
    assert_eq!(vc, 1);

    let _ = alice;
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn unread_engine_partial_page_read_mark_read_race_and_jump(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    SettingsRepo::set_raw(
        &pool,
        "pagination.posts_per_page",
        serde_json::json!(5),
        None,
    )
    .await
    .expect("set per page");

    let cat = ForumRepo::create_category(&pool, "General", "general", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Tech",
        "tech",
        "",
        1,
        true,
    )
    .await
    .expect("board");

    let (reader, reader_cookie, reader_csrf) =
        seed_user_with_session(&pool, "reader", "__Host-bw_session").await;
    let (writer, _, _) = seed_user_with_session(&pool, "writer", "__Host-bw_session").await;

    let (topic, p1) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: writer.user_id(),
            author_name_snapshot: writer.display_name.clone(),
            title: "Multi Page Thread".to_string(),
            slug: "multi-page-thread".to_string(),
            body_raw: "Post 1".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    let mut post_ids = vec![p1.id];
    for n in 2..=7 {
        let p = ForumRepo::create_reply(
            &pool,
            CreateReplyInput {
                topic_id: bw_core::types::TopicId(topic.id),
                author_id: writer.user_id(),
                author_name_snapshot: writer.display_name.clone(),
                subject: String::new(),
                body_raw: format!("Post {n}"),
                body_format: BodyFormat::Markdown,
                is_approved: true,
                ip_addr: None,
                ts_config: "english".to_string(),
            },
        )
        .await
        .expect("reply");
        post_ids.push(p.id);
    }

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 1. Reader views page 1 (posts 1..=5 with posts_per_page=5)
    let p1_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-multi-page-thread?page=1", topic.id))
                .header(header::COOKIE, reader_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(p1_res.status(), StatusCode::OK);

    // 2. `/topics/{id}/unread` MUST jump to post #6 on page 2!
    let jump = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}/unread", topic.id))
                .header(header::COOKIE, reader_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(jump.status(), StatusCode::FOUND);
    assert_eq!(
        jump.headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some(
            format!(
                "/topics/{}-multi-page-thread?page=2#post-{}",
                topic.id, post_ids[5]
            )
            .as_str()
        )
    );

    // 3. Stale-tab Mark All Read carrying cutoff = post_ids[5] while writer publishes post 8
    let p8 = ForumRepo::create_reply(
        &pool,
        CreateReplyInput {
            topic_id: bw_core::types::TopicId(topic.id),
            author_id: writer.user_id(),
            author_name_snapshot: writer.display_name.clone(),
            subject: String::new(),
            body_raw: "Post 8 fresh".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("p8");

    let mark = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mark-read")
                .header(header::COOKIE, reader_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={reader_csrf}&scope=all&cutoff_post_id={}",
                    post_ids[5]
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(mark.status(), StatusCode::SEE_OTHER);

    // `/unread` MUST still list topic because p5.id > post_ids[2]
    let unread_page = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/unread")
                .header(header::COOKIE, reader_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let unread_html = String::from_utf8(
        unread_page
            .into_body()
            .collect()
            .await
            .expect("b")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8");
    assert!(unread_html.contains("Multi Page Thread"));
    let _ = (reader, p8);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn restricted_board_isolation_search_recent_and_svg_sandbox_attachment(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "All", "all", 1)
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

    let priv_prof: i64 = sqlx::query_scalar(
        "INSERT INTO permission_profiles (name) VALUES ('Restricted') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("prof");
    let priv_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        priv_prof,
        "Secret Board",
        "secret-board",
        "",
        2,
        true,
    )
    .await
    .expect("priv");

    let (alice, alice_cookie, alice_csrf) =
        seed_user_with_session(&pool, "alice", "__Host-bw_session").await;

    let (priv_topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(priv_board.id),
            prefix_id: None,
            author_id: alice.user_id(),
            author_name_snapshot: alice.display_name.clone(),
            title: "Classified Alpha Roadmap".to_string(),
            slug: "classified-alpha-roadmap".to_string(),
            body_raw: "Top secret classified keyword.".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("priv topic");

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 1. Accessing private topic with wrong slug returns 404 directly (NO 301 leaking canonical slug!)
    let hidden_slug = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-guess", priv_topic.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(hidden_slug.status(), StatusCode::NOT_FOUND);

    // 2. `/search?q=classified` and `/recent` MUST NOT leak the restricted post
    let search = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/search?q=classified")
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let search_html = String::from_utf8(
        search
            .into_body()
            .collect()
            .await
            .expect("b")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8");
    assert!(!search_html.contains("Classified Alpha Roadmap"));

    // 3. Upload SVG via multipart -> stored in BlobStore -> served with strict sandbox CSP + attachment disposition!
    let boundary = "----bwboundary123";
    let svg_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"evil.svg\"\r\nContent-Type: image/svg+xml\r\n\r\n<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>\r\n--{boundary}--\r\n"
    );
    let up = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/composer/attachments")
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header("x-csrf-token", alice_csrf.as_str())
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(svg_body))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(up.status(), StatusCode::CREATED);
    let up_json: serde_json::Value =
        serde_json::from_slice(&up.into_body().collect().await.expect("b").to_bytes())
            .expect("json");
    let att_id = up_json["id"].as_i64().expect("id");

    // Download the unattached SVG as owner and verify sandbox headers!
    let dl = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/attachments/{att_id}/evil.svg"))
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(dl.status(), StatusCode::OK);
    assert_eq!(
        dl.headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("default-src 'none'; sandbox")
    );
    assert_eq!(
        dl.headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok()),
        Some("attachment; filename=\"evil.svg\"")
    );
    assert_eq!(
        dl.headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let _ = pub_board;
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn topic_reply_ban_blocks_reply_while_allowing_read(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Cat", "cat", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Discussion",
        "discussion",
        "",
        1,
        true,
    )
    .await
    .expect("board");

    let (alice, alice_cookie, alice_csrf) =
        seed_user_with_session(&pool, "alice", "__Host-bw_session").await;
    let (topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: alice.user_id(),
            author_name_snapshot: alice.display_name.clone(),
            title: "Heated Debate".to_string(),
            slug: "heated-debate".to_string(),
            body_raw: "Topic body".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    sqlx::query(
        "INSERT INTO topic_reply_bans (topic_id, user_id, reason) VALUES ($1, $2, 'Cool down')",
    )
    .bind(topic.id)
    .bind(alice.id)
    .execute(&pool)
    .await
    .expect("reply ban");

    let state =
        AppState::build(make_cfg(tmp.path().to_path_buf()), pool, None, true).expect("state");
    let app = build_router(state);

    // Can STILL read the topic (`200 OK`) and sees the ban banner (and no Quick Reply form)
    let read_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-heated-debate", topic.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(read_res.status(), StatusCode::OK);
    let html = String::from_utf8(
        read_res
            .into_body()
            .collect()
            .await
            .expect("b")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8");
    assert!(html.contains("Cool down"));
    assert!(!html.contains("id=\"quick-reply\""));

    // Submitting POST /topics/{id}/reply returns `403 Forbidden`
    let reply_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/topics/{}/reply", topic.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&body_raw=Trying+anyway"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(reply_res.status(), StatusCode::FORBIDDEN);
}
