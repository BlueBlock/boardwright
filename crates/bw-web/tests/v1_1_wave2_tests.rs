use std::io::{Cursor, Read as _, Write as _};
use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GUEST_GROUP_ID, GroupId, PasswordScheme,
    REGISTERED_GROUP_ID,
};
use bw_db::admin::AdminRepo;
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::jobs::JobsRepo;
use bw_db::settings::SettingsRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_db::wave2::DataExportRepo;
use bw_web::auth_middleware::sha256_bytes;
use bw_web::config::AppConfig;
use bw_web::mailer::SmtpMailer;
use bw_web::router::build_router;
use bw_web::state::{AppState, LiveEvent};
use bw_web::url::slugify;
use bw_web::worker::execute_claimed_job;
use futures_util::StreamExt as _;
use http_body_util::BodyExt as _;
use sqlx::PgPool;
use tempfile::TempDir;
use tower::ServiceExt as _;
use zeroize::Zeroizing;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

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
    primary_group_id: GroupId,
) -> (bw_db::users::UserRecord, String, String) {
    let pw = Zeroizing::new("wave2-v11-pass-123".to_string());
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
    let raw_tok = format!("tok-w2-{username}");
    let csrf_secret = [53_u8; 32];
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

/// Minimal 1x1 PNG bytes for synthetic smiley pack testing.
fn tiny_png_bytes() -> Vec<u8> {
    vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, b'I', b'D', b'A', b'T', 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, b'I',
        b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ]
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn reactions_toggle_admin_upsert_and_smiley_pack_upload(pool: PgPool) {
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
        "Hangout",
        1,
        true,
    )
    .await
    .expect("board");

    let (admin, admin_cookie, admin_csrf) = seed_user(&pool, "admin_rx", GroupId(1)).await;
    let (_member, member_cookie, member_csrf) =
        seed_user(&pool, "member_rx", REGISTERED_GROUP_ID).await;

    let (topic, first_post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Reactions Launch".to_string(),
            slug: "reactions-launch".to_string(),
            body_raw: "Try reacting to this post!".to_string(),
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
    let app = build_router(state.clone());

    // 1. Topic view renders seeded reactions bar
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-{}", topic.id, topic.slug))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);
    let html = body_text(res).await;
    assert!(html.contains("bw-reactions-bar"));
    assert!(html.contains("name=\"reaction_key\" value=\"like\""));

    // 2. Toggle 'like' ON then OFF via JSON AJAX
    let toggle_body = format!(
        "_csrf={member_csrf}&post_id={}&reaction_key=like",
        first_post.id
    );
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/plugins/reactions/toggle")
                .header(header::COOKIE, &member_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::ACCEPT, "application/json")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(toggle_body.clone()))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);
    let j: serde_json::Value = serde_json::from_str(&body_text(res).await).expect("json");
    assert_eq!(j["active"], true);
    assert_eq!(j["count"], 1);

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/plugins/reactions/toggle")
                .header(header::COOKIE, &member_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::ACCEPT, "application/json")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(toggle_body.clone()))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);
    let j2: serde_json::Value = serde_json::from_str(&body_text(res).await).expect("json");
    assert_eq!(j2["active"], false);
    assert_eq!(j2["count"], 0);

    // 3. Admin adds a custom reaction type
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/reactions")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&reaction_key=rocket&emoji=%F0%9F%9A%80&label=Rocket&sort_order=20&is_enabled=1"
                )))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);

    // 4. Admin uploads a synthetic custom smiley pack .zip
    let mut zbuf = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut zbuf);
        zw.start_file("party.png", SimpleFileOptions::default())
            .expect("start");
        zw.write_all(&tiny_png_bytes()).expect("write png");
        zw.finish().expect("finish");
    }
    let boundary = "----bwSmileyPackBoundary77";
    let mut mp = Vec::new();
    mp.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\n{admin_csrf}\r\n"
        )
        .as_bytes(),
    );
    mp.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"pack\"; filename=\"pack.zip\"\r\nContent-Type: application/zip\r\n\r\n"
        )
        .as_bytes(),
    );
    mp.extend_from_slice(&zbuf.into_inner());
    mp.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/smileys/pack")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(mp))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);

    let smileys = AdminRepo::list_smileys(&pool).await.expect("smileys");
    assert!(smileys.iter().any(|s| s.code == ":party:"));

    // Uploaded smiley asset is served cleanly from BlobStore
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/assets/smileys/party.png")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("image/png")
    );

    // 5. Disabling the reactions plugin turns off toggle endpoint (404)
    SettingsRepo::set_raw(
        &pool,
        "plugin.reactions.enabled",
        serde_json::json!(false),
        Some(admin.user_id()),
    )
    .await
    .expect("disable");
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/plugins/reactions/toggle")
                .header(header::COOKIE, &member_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(toggle_body))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn command_palette_rbac_and_sse_live_events(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Main", "main", 1)
        .await
        .expect("cat");
    let pub_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Public Plaza",
        "public-plaza",
        "Open",
        1,
        true,
    )
    .await
    .expect("pub_board");

    let staff_profile = AdminRepo::create_permission_profile(&pool, "Staff Only W2")
        .await
        .expect("profile");
    AdminRepo::set_board_permission(
        &pool,
        staff_profile.id,
        GUEST_GROUP_ID,
        "board.view",
        "deny",
    )
    .await
    .expect("deny guest");
    AdminRepo::set_board_permission(
        &pool,
        staff_profile.id,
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
        staff_profile.id,
        "Secret Vault",
        "secret-vault",
        "Hidden",
        2,
        true,
    )
    .await
    .expect("priv_board");

    let (admin, admin_cookie, _) = seed_user(&pool, "admin_sse", GroupId(1)).await;
    let (_member, member_cookie, _) = seed_user(&pool, "member_sse", REGISTERED_GROUP_ID).await;

    let (pub_topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Live Thread".to_string(),
            slug: "live-thread".to_string(),
            body_raw: "Hello SSE".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("pub_topic");
    let (priv_topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(priv_board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Private Staff Thread".to_string(),
            slug: "private-staff-thread".to_string(),
            body_raw: "Confidential".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("priv_topic");

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state.clone());

    // 1. Command Palette RBAC: guest sees Public Plaza, never Secret Vault
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/palette")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);
    let guest_palette = body_text(res).await;
    assert!(guest_palette.contains("Public Plaza"));
    assert!(!guest_palette.contains("Secret Vault"));

    // Admin sees both boards and Admin entries
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/palette")
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);
    let admin_palette = body_text(res).await;
    assert!(admin_palette.contains("Public Plaza"));
    assert!(admin_palette.contains("Secret Vault"));
    assert!(admin_palette.contains("Admin Control Panel"));

    // 2. SSE RBAC: guest/member requesting private topic stream gets 404
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/events/stream?topic_id={}", priv_topic.id))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // 3. SSE live event delivery on public topic
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/events/stream?topic_id={}", pub_topic.id))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);
    let mut stream = res.into_body().into_data_stream();

    // Send a live reply event and read the first SSE chunk
    let _ = state.live_tx.send(LiveEvent::TopicReply {
        topic_id: pub_topic.id,
        board_id: pub_board.id,
        post_id: 999,
        author_id: None,
        author_name: "Tester".to_string(),
    });
    let chunk = tokio::time::timeout(std::time::Duration::from_secs(3), stream.next())
        .await
        .expect("sse timeout")
        .expect("sse item")
        .expect("sse bytes");
    let frame = String::from_utf8_lossy(&chunk);
    assert!(
        frame.contains("topic_reply") && frame.contains("Tester"),
        "expected topic_reply SSE frame, got: {frame}"
    );
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn new_member_probation_staff_notes_isolation_and_data_export_zip(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Community", "community", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Introductions",
        "introductions",
        "Welcome",
        1,
        true,
    )
    .await
    .expect("board");

    let (admin, admin_cookie, admin_csrf) = seed_user(&pool, "admin_w2", GroupId(1)).await;
    let (newbie, newbie_cookie, newbie_csrf) =
        seed_user(&pool, "newbie_w2", REGISTERED_GROUP_ID).await;
    let (_other, other_cookie, _other_csrf) =
        seed_user(&pool, "other_w2", REGISTERED_GROUP_ID).await;

    // Enable New-Member Probation: threshold = 2 posts, hold posts containing links
    SettingsRepo::set_raw(
        &pool,
        "security.probation_post_threshold",
        serde_json::json!(2),
        Some(admin.user_id()),
    )
    .await
    .expect("set thresh");
    SettingsRepo::set_raw(
        &pool,
        "security.probation_block_links",
        serde_json::json!(true),
        Some(admin.user_id()),
    )
    .await
    .expect("set links");

    let (topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Welcome Thread".to_string(),
            slug: "welcome-thread".to_string(),
            body_raw: "Say hello!".to_string(),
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
    let app = build_router(state.clone());

    // 1a. Probation: newbie (0 posts) posting a link is held unapproved
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/topics/{}/reply", topic.id))
                .header(header::COOKIE, &newbie_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={newbie_csrf}&body_raw=Check+out+https%3A%2F%2Fspam.example.invalid"
                )))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let held_approved: bool = sqlx::query_scalar(
        "SELECT is_approved FROM posts WHERE author_id = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(newbie.id)
    .fetch_one(&pool)
    .await
    .expect("held query");
    assert!(
        !held_approved,
        "new member link post should be held under probation"
    );

    // 1b. Probation: newbie posting plain text (no link) is auto-approved
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/topics/{}/reply", topic.id))
                .header(header::COOKIE, &newbie_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={newbie_csrf}&body_raw=Hello+everyone+glad+to+be+here"
                )))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let plain_approved: bool = sqlx::query_scalar(
        "SELECT is_approved FROM posts WHERE author_id = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(newbie.id)
    .fetch_one(&pool)
    .await
    .expect("plain query");
    assert!(
        plain_approved,
        "plain post without links should auto-approve"
    );

    // 1c. Graduate newbie to post_count = 2 -> link post now auto-approves!
    sqlx::query("UPDATE users SET post_count = 2 WHERE id = $1")
        .bind(newbie.id)
        .execute(&pool)
        .await
        .expect("graduate");
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/topics/{}/reply", topic.id))
                .header(header::COOKIE, &newbie_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={newbie_csrf}&body_raw=My+blog+is+https%3A%2F%2Fdocs.example.com"
                )))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let grad_approved: bool = sqlx::query_scalar(
        "SELECT is_approved FROM posts WHERE author_id = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(newbie.id)
    .fetch_one(&pool)
    .await
    .expect("grad query");
    assert!(
        grad_approved,
        "graduated member link post should auto-approve"
    );

    // 2. Private Staff Notes: admin creates notes on newbie's profile and topic
    let secret_user_note = "CONFIDENTIAL_STAFF_NOTE_USER_9812";
    let secret_topic_note = "CONFIDENTIAL_STAFF_NOTE_TOPIC_4421";

    // Non-staff trying to POST /mod/notes gets 403 Forbidden
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mod/notes")
                .header(header::COOKIE, &newbie_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={newbie_csrf}&target_type=user&target_id={}&body=sneaky",
                    newbie.id
                )))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Admin adds user note + topic note
    for (ttype, tid, body) in [
        ("user", newbie.id, secret_user_note),
        ("topic", topic.id, secret_topic_note),
    ] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mod/notes")
                    .header(header::COOKIE, &admin_cookie)
                    .header(header::ORIGIN, "https://community.example.com")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "_csrf={admin_csrf}&target_type={ttype}&target_id={tid}&body={body}"
                    )))
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(res.status(), StatusCode::SEE_OTHER);
    }

    // Admin sees both notes; regular member NEVER sees either note!
    let newbie_slug = slugify(&newbie.username);
    let admin_prof_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/users/{}-{}", newbie.id, newbie_slug))
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(admin_prof_res.status(), StatusCode::OK);
    let admin_prof = body_text(admin_prof_res).await;
    assert!(admin_prof.contains(secret_user_note));

    let member_prof_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/users/{}-{}", newbie.id, newbie_slug))
                .header(header::COOKIE, &newbie_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(member_prof_res.status(), StatusCode::OK);
    let member_prof = body_text(member_prof_res).await;
    assert!(!member_prof.contains(secret_user_note));

    let admin_topic = body_text(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/topics/{}-{}", topic.id, topic.slug))
                    .header(header::COOKIE, &admin_cookie)
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp"),
    )
    .await;
    assert!(admin_topic.contains(secret_topic_note));

    let member_topic = body_text(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/topics/{}-{}", topic.id, topic.slug))
                    .header(header::COOKIE, &newbie_cookie)
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp"),
    )
    .await;
    assert!(!member_topic.contains(secret_topic_note));

    // 3. Self-serve "Download My Data" ZIP export (async job + strict owner-only download)
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/account/export")
                .header(header::COOKIE, &newbie_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={newbie_csrf}")))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);

    let exports = DataExportRepo::list_for_user(&pool, newbie.user_id())
        .await
        .expect("list exports");
    assert_eq!(exports.len(), 1);
    let export_id = exports[0].id;

    // Claim and run the background `user.export_data` job
    let mailer = SmtpMailer::new(state.config.smtp.clone());
    let mut ran_export = false;
    while let Some(job) = JobsRepo::claim_next(&pool, "test-worker")
        .await
        .expect("claim")
    {
        if job.kind == "user.export_data" {
            ran_export = true;
        }
        execute_claimed_job(&state, &mailer, job).await;
    }
    assert!(ran_export, "expected user.export_data job to be enqueued");

    // Different user trying to download newbie's export gets 403 Forbidden!
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/settings/account/export/{export_id}"))
                .header(header::COOKIE, &other_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Owner downloads valid ZIP containing profile.json & posts.json
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/settings/account/export/{export_id}"))
                .header(header::COOKIE, &newbie_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/zip")
    );
    let zip_bytes = res
        .into_body()
        .collect()
        .await
        .expect("zip bytes")
        .to_bytes();
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes)).expect("valid zip");
    let mut prof_str = String::new();
    archive
        .by_name("profile.json")
        .expect("profile.json")
        .read_to_string(&mut prof_str)
        .expect("read profile");
    assert!(prof_str.contains("newbie_w2"));

    let mut posts_str = String::new();
    archive
        .by_name("posts.json")
        .expect("posts.json")
        .read_to_string(&mut posts_str)
        .expect("read posts");
    assert!(posts_str.contains("Hello everyone glad to be here"));
}
