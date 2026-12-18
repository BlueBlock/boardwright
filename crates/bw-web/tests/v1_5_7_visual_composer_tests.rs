use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GroupId, PasswordScheme, PostId,
    REGISTERED_GROUP_ID,
};
use bw_db::forum::{CreateTopicInput, ForumRepo};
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
    let pw = Zeroizing::new("v157-test-secret-pass-99".to_string());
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
    let raw_tok = format!("tok-v157-{username}");
    let csrf_secret = [66_u8; 32];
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
async fn bp022_bp023_composer_mode_preference_and_clean_bbcode_labels(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state.clone());

    let (admin, admin_cookie, admin_csrf) =
        seed_user(&pool, "visadmin", "Visual Admin", GroupId(1)).await;
    let (_member, member_cookie, member_csrf) =
        seed_user(&pool, "vismem", "Visual Member", REGISTERED_GROUP_ID).await;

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

    // 1. Default composer_mode is 'visual' and visual-editor.js is loaded locally (no CDN)
    let res_nt = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}/new-topic", board.id))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res_nt.status(), StatusCode::OK);
    let nt_html = body_text(res_nt).await;
    assert!(nt_html.contains("data-bw-composer-mode=\"visual\""));
    assert!(nt_html.contains("visual-editor.js"));
    assert!(nt_html.contains("data-bw-tab=\"visual\""));
    assert!(nt_html.contains("data-bw-tab=\"source\""));
    assert!(!nt_html.contains("SMF BBCode"));

    // 2. Switching composer_mode to 'source' in /settings/preferences persists to DB & HTML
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
                    "_csrf={member_csrf}&timezone=UTC&default_post_format=markdown&composer_mode=source"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res_pref.status(), StatusCode::SEE_OTHER);

    let res_nt2 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}/new-topic", board.id))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let nt2_html = body_text(res_nt2).await;
    assert!(nt2_html.contains("data-bw-composer-mode=\"source\""));

    // 3. Clean BBCode labels (no "SMF BBCode" or raw ">smf_bbcode<" visible to users)
    let (topic, post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Classic BBCode Thread".to_string(),
            slug: "classic-bbcode-thread".to_string(),
            body_raw: "[b]Hello[/b]".to_string(),
            body_format: BodyFormat::SmfBbcode,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    // Create a revision so we can verify /posts/{id}/revisions label too
    ForumRepo::edit_post(
        &pool,
        PostId(post.id),
        admin.user_id(),
        &admin.display_name,
        None,
        "[b]Hello updated[/b]",
        "label test",
        0,
        "english",
    )
    .await
    .expect("edit");

    let res_topic = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-classic-bbcode-thread", topic.id))
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let topic_html = body_text(res_topic).await;
    assert!(topic_html.contains("<div>BBCode</div>"));
    assert!(!topic_html.contains("<div>smf_bbcode</div>"));
    assert!(!topic_html.contains("SMF BBCode"));

    let res_edit = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/posts/{}/edit", post.id))
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let edit_html = body_text(res_edit).await;
    assert!(edit_html.contains("<code>BBCode</code>"));
    assert!(!edit_html.contains("<code>smf_bbcode</code>"));

    let res_revs = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/posts/{}/revisions", post.id))
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let revs_html = body_text(res_revs).await;
    assert!(revs_html.contains("<code>BBCode</code>"));
    assert!(!revs_html.contains("<code>smf_bbcode</code>"));

    let res_admin = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin/settings")
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let admin_html = body_text(res_admin).await;
    assert!(!admin_html.contains("SMF BBCode"));
    let _ = admin_csrf;
}
