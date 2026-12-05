use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GUEST_GROUP_ID, GroupId, PasswordScheme,
    REGISTERED_GROUP_ID, TopicId,
};
use bw_db::admin::AdminRepo;
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::settings::SettingsRepo;
use bw_db::tags::TagRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_web::auth_middleware::sha256_bytes;
use bw_web::config::AppConfig;
use bw_web::router::build_router;
use bw_web::state::AppState;
use http_body_util::BodyExt as _;
use sha2::{Digest as _, Sha256};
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
    let pw = Zeroizing::new("v13-pass-secret-123".to_string());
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
    let raw_tok = format!("tok-v13-{username}");
    let csrf_secret = [83_u8; 32];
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

fn signed_inbox_req(uri: &str, payload: &serde_json::Value) -> Request<Body> {
    let body = payload.to_string();
    let digest = format!(
        "SHA-256={}",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(body.as_bytes()))
    );
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("digest", digest)
        .header(
            "signature",
            "keyId=\"https://remote.example/users/u#main-key\",signature=\"sig\"",
        )
        .body(Body::from(body))
        .expect("req")
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn federation_defederation_blocks_subdomains_purges_followers_and_ingests_remote_replies(
    pool: PgPool,
) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "General", "general", 1)
        .await
        .expect("cat");
    let pub_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Federation Square",
        "federation-square",
        "Open",
        1,
        true,
    )
    .await
    .expect("pub_board");

    let staff_prof = AdminRepo::create_permission_profile(&pool, "Staff Priv v13")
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
        "Private Ops",
        "private-ops",
        "Hidden",
        2,
        true,
    )
    .await
    .expect("priv_board");

    let (admin, admin_cookie, admin_csrf) = seed_user(&pool, "admin_v13", GroupId(1)).await;
    for (k, v) in [
        ("federation.enabled", true),
        ("federation.allow_remote_replies", true),
        ("federation.moderate_remote_replies", true),
    ] {
        SettingsRepo::set_raw(&pool, k, serde_json::json!(v), Some(admin.user_id()))
            .await
            .expect("setting");
    }

    let (pub_topic, pub_post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Fediverse Discussion".to_string(),
            slug: "fediverse-discussion".to_string(),
            body_raw: "Reply from anywhere!".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("pub_topic");
    let (_priv_topic, priv_post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(priv_board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Internal".to_string(),
            slug: "internal".to_string(),
            body_raw: "Hidden".to_string(),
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
    let app = build_router(state);

    let inbox_uri = format!("/federation/boards/{}/inbox", pub_board.id);

    // 1. Subdomain actor follows public board -> accepted & counted
    let follow = serde_json::json!({
        "@context": "https://www.w3.org/ns/activitystreams",
        "id": "https://sub.spam.example/follows/1",
        "type": "Follow",
        "actor": "https://sub.spam.example/users/bot",
        "inbox": "https://sub.spam.example/users/bot/inbox",
        "object": format!("https://community.example.com/federation/boards/{}", pub_board.id),
    });
    let res = app
        .clone()
        .oneshot(signed_inbox_req(&inbox_uri, &follow))
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::ACCEPTED);

    // 2. Admin suspends parent domain `spam.example` -> purges subdomain follower & returns 403!
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/federation/block")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&domain=spam.example&policy=suspend&reason=Spam+instance"
                )))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);

    let fol_after = body_text(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/federation/boards/{}/followers", pub_board.id))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp"),
    )
    .await;
    assert!(
        fol_after.contains("\"totalItems\":0"),
        "suspending parent domain must purge subdomain followers"
    );

    let res = app
        .clone()
        .oneshot(signed_inbox_req(&inbox_uri, &follow))
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // 3. Allowed remote actor posts Create(Note) reply (held for moderation + XSS sanitized + idempotent)
    let remote_reply = serde_json::json!({
        "@context": "https://www.w3.org/ns/activitystreams",
        "id": "https://fedi.good.example/activities/reply-1",
        "type": "Create",
        "actor": "https://fedi.good.example/users/carol",
        "object": {
            "id": "https://fedi.good.example/notes/1",
            "type": "Note",
            "inReplyTo": format!("https://community.example.com/federation/posts/{}", pub_post.id),
            "content": "<script>alert(1)</script><p>Hello from the Fediverse!</p>"
        }
    });
    let res = app
        .clone()
        .oneshot(signed_inbox_req(&inbox_uri, &remote_reply))
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::ACCEPTED);

    // Duplicate delivery is idempotent
    let res = app
        .clone()
        .oneshot(signed_inbox_req(&inbox_uri, &remote_reply))
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::ACCEPTED);

    let rows: Vec<(bool, String, String)> = sqlx::query_as(
        "SELECT is_approved, author_name_snapshot, body_html_cache
         FROM posts
         WHERE topic_id = $1 AND author_id IS NULL",
    )
    .bind(pub_topic.id)
    .fetch_all(&pool)
    .await
    .expect("query remote posts");
    assert_eq!(
        rows.len(),
        1,
        "idempotency must prevent duplicate remote replies"
    );
    assert!(
        !rows[0].0,
        "remote reply should be held unapproved by default"
    );
    assert!(rows[0].1.contains("@carol@fedi.good.example"));
    assert!(rows[0].2.contains("Hello from the Fediverse!"));
    assert!(!rows[0].2.contains("<script>"));

    // 4. Remote reply targeting a restricted/private post is ignored (zero leak)
    let priv_reply = serde_json::json!({
        "@context": "https://www.w3.org/ns/activitystreams",
        "id": "https://fedi.good.example/activities/reply-priv",
        "type": "Create",
        "actor": "https://fedi.good.example/users/carol",
        "object": {
            "id": "https://fedi.good.example/notes/priv",
            "type": "Note",
            "inReplyTo": format!("https://community.example.com/federation/posts/{}", priv_post.id),
            "content": "<p>Sneaky reply to private board</p>"
        }
    });
    let res = app
        .clone()
        .oneshot(signed_inbox_req("/federation/inbox", &priv_reply))
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let priv_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint FROM posts WHERE board_id = $1 AND author_id IS NULL",
    )
    .bind(priv_board.id)
    .fetch_one(&pool)
    .await
    .expect("priv count");
    assert_eq!(priv_count, 0);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn topic_tags_rbac_isolation_and_mention_autocomplete(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Dev", "dev", 1)
        .await
        .expect("cat");
    let pub_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Rust Board",
        "rust-board",
        "Public",
        1,
        true,
    )
    .await
    .expect("pub_board");

    let staff_prof = AdminRepo::create_permission_profile(&pool, "Staff Tags v13")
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
        "Secret Staff Board",
        "secret-staff-board",
        "Hidden",
        2,
        true,
    )
    .await
    .expect("priv_board");

    let (admin, admin_cookie, _) = seed_user(&pool, "admin_tags", GroupId(1)).await;
    let (alice, alice_cookie, alice_csrf) =
        seed_user(&pool, "alice_v13", REGISTERED_GROUP_ID).await;
    let (_bob, bob_cookie, bob_csrf) = seed_user(&pool, "bob_v13", REGISTERED_GROUP_ID).await;

    let (pub_topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: alice.user_id(),
            author_name_snapshot: alice.display_name.clone(),
            title: "Public Rust Guide".to_string(),
            slug: "public-rust-guide".to_string(),
            body_raw: "Guide body".to_string(),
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
            title: "CLASSIFIED_RUST_INCIDENT".to_string(),
            slug: "classified-rust-incident".to_string(),
            body_raw: "Private".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("priv_topic");

    TagRepo::sync_topic_tags(&pool, TopicId(pub_topic.id), "rust, homelab")
        .await
        .expect("tag pub");
    TagRepo::sync_topic_tags(&pool, TopicId(priv_topic.id), "rust")
        .await
        .expect("tag priv");

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 1. Tag page RBAC isolation: guest sees Public Rust Guide, never CLASSIFIED_RUST_INCIDENT
    let guest_tag = body_text(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/tags/rust")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp"),
    )
    .await;
    assert!(guest_tag.contains("Public Rust Guide"));
    assert!(!guest_tag.contains("CLASSIFIED_RUST_INCIDENT"));

    let admin_tag = body_text(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/tags/rust")
                    .header(header::COOKIE, &admin_cookie)
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp"),
    )
    .await;
    assert!(admin_tag.contains("Public Rust Guide"));
    assert!(admin_tag.contains("CLASSIFIED_RUST_INCIDENT"));

    // 2. Non-OP non-mod cannot edit another user's topic tags (403); OP can (303)
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/topics/{}/tags", pub_topic.id))
                .header(header::COOKIE, &bob_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={bob_csrf}&tags=hijack")))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/topics/{}/tags", pub_topic.id))
                .header(header::COOKIE, &alice_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={alice_csrf}&tags=rust,async")))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);

    // 3. @mention autocomplete requires auth (401 for guest) and returns matches for members
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/users/suggest?q=al")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/users/suggest?q=al")
                .header(header::COOKIE, &bob_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);
    let json_txt = body_text(res).await;
    assert!(json_txt.contains("alice_v13"));
}
