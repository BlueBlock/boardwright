use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GroupId, PasswordScheme, PostId,
    REGISTERED_GROUP_ID, TopicId,
};
use bw_db::admin::AdminRepo;
use bw_db::forum::{CreateReplyInput, CreateTopicInput, ForumRepo};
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
    let pw = Zeroizing::new("v155-test-secret-pass-99".to_string());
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
    let raw_tok = format!("tok-v155-{username}");
    let csrf_secret = [88_u8; 32];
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

async fn upload_test_gif(
    app: &axum::Router,
    cookie: &str,
    csrf: &str,
    filename: &str,
) -> serde_json::Value {
    let gif_1x1: &[u8] = &[
        0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0xFF, 0xFF,
        0xFF, 0x00, 0x00, 0x00, 0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x02,
        0x02, 0x44, 0x01, 0x00, 0x3B,
    ];
    let boundary = "----BwV155AttachBoundary";
    let mut mp = Vec::new();
    mp.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: image/gif\r\n\r\n"
        )
        .as_bytes(),
    );
    mp.extend_from_slice(gif_1x1);
    mp.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/composer/attachments")
                .header(header::COOKIE, cookie)
                .header("x-csrf-token", csrf)
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(mp))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::CREATED);
    serde_json::from_str(&body_text(res).await).expect("json")
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn bp013_bp014_bp016_board_index_icons_subboard_grid_rollup_rss_and_hide_avatars(
    pool: PgPool,
) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Workshop", "workshop", 1)
        .await
        .expect("cat");
    let parent = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Mechanical",
        "mechanical",
        "All technical help",
        1,
        true,
    )
    .await
    .expect("parent");
    let sub_public = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        Some(BoardId(parent.id)),
        1,
        "Engine How-Tos",
        "engine-how-tos",
        "Guides",
        1,
        true,
    )
    .await
    .expect("sub_public");
    // Profile 2 = Staff/Admin Only (not viewable by registered members)
    let staff_profile_id: i64 = sqlx::query_scalar(
        "INSERT INTO permission_profiles (name) VALUES ('Staff Secret') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("profile");
    sqlx::query(
        "INSERT INTO board_permissions (profile_id, group_id, permission_key, effect)
         VALUES ($1, 1, 'board.view', 'allow'), ($1, 1, 'topic.create', 'allow')",
    )
    .bind(staff_profile_id)
    .execute(&pool)
    .await
    .expect("perm");
    let sub_secret = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        Some(BoardId(parent.id)),
        staff_profile_id,
        "Secret Mod Notes",
        "secret-mod-notes",
        "Hidden child",
        2,
        true,
    )
    .await
    .expect("sub_secret");

    let (admin, _admin_cookie, _admin_csrf) =
        seed_user(&pool, "tech_admin", "Tech Admin", GroupId(1)).await;
    let (member, member_cookie, _member_csrf) =
        seed_user(&pool, "reader_one", "Reader One", REGISTERED_GROUP_ID).await;

    // Post in accessible sub-board (unread for member)
    ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(sub_public.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Valve Clearance Guide".to_string(),
            slug: "valve-clearance-guide".to_string(),
            body_raw: "Step 1: measure cold.".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("pub topic");

    // Post in restricted sub-board (must NEVER roll up to member!)
    ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(sub_secret.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "CONFIDENTIAL STAFF TOPIC".to_string(),
            slug: "confidential-staff-topic".to_string(),
            body_raw: "Secret body.".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("secret topic");

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::OK);
    let html = body_text(res).await;

    assert!(
        html.contains("data-bw-collapse-toggle"),
        "category collapse toggle missing"
    );
    assert!(
        html.contains("bw-icon--board_sub_unread"),
        "parent should show sub-board-only unread icon"
    );
    assert!(
        html.contains("bw-icon--subboard_unread"),
        "sub-board should show unread speech-bubble icon"
    );
    assert!(html.contains("bw-subboards-grid"), "sub-board grid missing");
    assert!(html.contains("(1/1)"), "sub-board topic/post count missing");
    assert!(
        html.contains(&format!("/boards/{}/feed", parent.id)),
        "board RSS link missing"
    );
    assert!(
        html.contains("Valve Clearance Guide"),
        "accessible sub-board last post should roll up to parent"
    );
    assert!(
        html.contains("bw-mini-avatar"),
        "mini avatar/initials should render by default"
    );
    assert!(
        !html.contains("CONFIDENTIAL STAFF TOPIC"),
        "restricted sub-board last post must never leak"
    );
    assert!(
        !html.contains("Secret Mod Notes"),
        "restricted sub-board must never render"
    );

    // Verify hide_avatars user preference suppresses mini avatars
    sqlx::query("UPDATE users SET hide_avatars = TRUE WHERE id = $1")
        .bind(member.id)
        .execute(&pool)
        .await
        .expect("hide_avatars");

    let res_hidden = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let html_hidden = body_text(res_hidden).await;
    assert!(
        !html_hidden.contains("bw-mini-avatar"),
        "hide_avatars preference must suppress Last Post mini avatars"
    );
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn bp014_bp017_bp018_board_view_last_poster_sort_flags_op_badge_and_quote_api(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "General", "general", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Tech Talk",
        "tech-talk",
        "Discussions",
        1,
        true,
    )
    .await
    .expect("board");

    let (starter, starter_cookie, starter_csrf) =
        seed_user(&pool, "topic_op", "Topic Starter", REGISTERED_GROUP_ID).await;
    let (replier, replier_cookie, _replier_csrf) =
        seed_user(&pool, "last_replier", "Last Replier", REGISTERED_GROUP_ID).await;

    let (topic, first_post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: starter.user_id(),
            author_name_snapshot: starter.display_name.clone(),
            title: "Build Log Thread".to_string(),
            slug: "build-log-thread".to_string(),
            body_raw: "> Nested old quote\nFirst post details.".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    let reply = ForumRepo::create_reply(
        &pool,
        CreateReplyInput {
            topic_id: TopicId(topic.id),
            author_id: replier.user_id(),
            author_name_snapshot: replier.display_name.clone(),
            subject: "Re: Build Log Thread".to_string(),
            body_raw: "Awesome build!".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("reply");

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // Board view shows last poster attribution ("Last Replier"), mini avatar, sort control, participated flag
    let bv = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}-{}?sort=replies", board.id, board.slug))
                .header(header::COOKIE, &starter_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(bv.status(), StatusCode::OK);
    let bv_html = body_text(bv).await;
    assert!(
        bv_html.contains("Last Replier"),
        "topic list must show last poster display name"
    );
    assert!(
        bv_html.contains("bw-mini-avatar"),
        "topic list must render mini avatar/initials"
    );
    assert!(
        bv_html.contains("bw-icon--participated"),
        "participated indicator missing for topic author"
    );
    assert!(bv_html.contains("name=\"sort\""), "sort selector missing");
    assert!(
        bv_html.contains("bw-viewers-strip"),
        "board viewers strip missing"
    );

    // Topic view shows OP badge, 1-click Quote, copy-link, clean popovers, and Quick Reply toolbar
    let tv = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-{}", topic.id, topic.slug))
                .header(header::COOKIE, &replier_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(tv.status(), StatusCode::OK);
    let tv_html = body_text(tv).await;
    assert!(tv_html.contains("bw-badge--op"), "OP badge missing");
    assert!(
        tv_html.contains("data-bw-quickquote"),
        "1-click quote button missing"
    );
    assert!(
        tv_html.contains("data-bw-copy-link"),
        "copy permalink button missing"
    );
    assert!(
        tv_html.contains("bw-inline-popover"),
        "report popover missing"
    );
    assert!(
        tv_html.contains("data-bw-composer-toolbar"),
        "quick reply composer toolbar missing"
    );

    // 1-click Quote API strips nested quotes and honors requested format
    let q_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/posts/{}/quote?format=smf_bbcode", first_post.id))
                .header(header::COOKIE, &replier_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(q_res.status(), StatusCode::OK);
    let q_json: serde_json::Value = serde_json::from_str(&body_text(q_res).await).expect("json");
    let quote_str = q_json["quote"].as_str().expect("quote");
    assert!(quote_str.starts_with("[quote author=Topic Starter"));
    assert!(quote_str.contains("First post details."));
    assert!(
        !quote_str.contains("Nested old quote"),
        "nested quote must be stripped"
    );

    // Soft-deleted post must NOT be quotable
    sqlx::query("UPDATE posts SET deleted_at = NOW() WHERE id = $1")
        .bind(reply.id)
        .execute(&pool)
        .await
        .expect("soft delete");
    let del_q = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/posts/{}/quote", reply.id))
                .header(header::COOKIE, &starter_cookie)
                .header("x-csrf-token", &starter_csrf)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(del_q.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn bp015_edit_post_attachment_binding_removal_and_preview_parity(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Media", "media", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Showroom",
        "showroom",
        "Photos",
        1,
        true,
    )
    .await
    .expect("board");

    AdminRepo::create_smiley(&pool, ":wrench:", "wrench.png", "Wrench", 1, true)
        .await
        .expect("smiley");

    let (author, cookie, csrf) =
        seed_user(&pool, "photo_editor", "Photo Editor", REGISTERED_GROUP_ID).await;

    let (_topic, post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: author.user_id(),
            author_name_snapshot: author.display_name.clone(),
            title: "My BBCode Showcase".to_string(),
            slug: "my-bbcode-showcase".to_string(),
            body_raw: "Initial body".to_string(),
            body_format: BodyFormat::SmfBbcode,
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

    // Upload two draft images
    let up1 = upload_test_gif(&app, &cookie, &csrf, "shot1.gif").await;
    let att1 = up1["id"].as_i64().expect("att1");
    assert_eq!(up1["is_image"].as_bool(), Some(true));
    assert!(
        up1["url"]
            .as_str()
            .is_some_and(|u| u.contains("/attachments/"))
    );

    let up2 = upload_test_gif(&app, &cookie, &csrf, "discard.gif").await;
    let att2 = up2["id"].as_i64().expect("att2");

    // Delete second draft via DELETE /composer/attachments/{id}
    let del_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/composer/attachments/{att2}"))
                .header(header::COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(del_res.status(), StatusCode::NO_CONTENT);
    let att2_exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM attachments WHERE id = $1")
        .bind(att2)
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(att2_exists, 0);

    // Live Preview renders BOTH custom smileys AND draft [attach=ID] in smf_bbcode mode!
    let prev = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/composer/preview")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={csrf}&body_format=smf_bbcode&attachment_ids={att1}&body_raw=Fixed+%3Awrench%3A+%5Battach%3D{att1}%5D"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(prev.status(), StatusCode::OK);
    let prev_html = body_text(prev).await;
    assert!(
        prev_html.contains("bw-smiley"),
        "preview must render custom smileys"
    );
    assert!(
        prev_html.contains("wrench.png"),
        "preview must resolve smiley asset"
    );
    assert!(
        prev_html.contains("bw-inline-attach"),
        "preview must resolve draft [attach=ID]"
    );

    // Edit Post binds dragged/dropped attachment_ids AND updates rendered HTML cache
    let edit_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/posts/{}/edit", post.id))
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={csrf}&body_raw=Updated+%3Awrench%3A+%5Battach%3D{att1}%5D&attachment_ids={att1}"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(edit_res.status(), StatusCode::SEE_OTHER);

    let bound_pid: Option<i64> =
        sqlx::query_scalar("SELECT post_id FROM attachments WHERE id = $1")
            .bind(att1)
            .fetch_one(&pool)
            .await
            .expect("post_id");
    assert_eq!(
        bound_pid,
        Some(post.id),
        "edit_post_post must bind newly uploaded attachment"
    );

    let updated_post = ForumRepo::get_post(&pool, PostId(post.id))
        .await
        .expect("get")
        .expect("some");
    assert!(updated_post.body_html_cache.contains("bw-inline-attach"));
    assert!(updated_post.body_html_cache.contains("wrench.png"));

    // GET /posts/{id}/edit shows existing attachment in tray
    let edit_get = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/posts/{}/edit", post.id))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(edit_get.status(), StatusCode::OK);
    let edit_html = body_text(edit_get).await;
    assert!(edit_html.contains(&format!("data-bw-existing-attach=\"{att1}\"")));
    assert!(edit_html.contains("shot1.gif"));

    // Removing existing attachment during edit deletes it cleanly
    let remove_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/posts/{}/edit", post.id))
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={csrf}&body_raw=Removed+photo&remove_attachment_ids={att1}"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(remove_res.status(), StatusCode::SEE_OTHER);

    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM attachments WHERE id = $1")
        .bind(att1)
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(
        remaining, 0,
        "removed attachment must be deleted on edit save"
    );
}
