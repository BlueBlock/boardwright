use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use bw_core::password::{Argon2Config, hash_password};
use bw_core::rbac::PermissionEffect;
use bw_core::types::{
    AccountStatus, BodyFormat, CategoryId, GroupId, PasswordScheme, REGISTERED_GROUP_ID,
};
use bw_db::admin::AdminRepo;
use bw_db::forum::ForumRepo;
use bw_db::polls::PollRepo;
use bw_db::profile::ProfileRepo;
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
            display_name: format!("Display {username}"),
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
    .expect("create user");

    let raw_tok = format!("sess-{username}");
    let csrf_secret = [11u8; 32];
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
async fn pm_threads_joined_at_fence_labels_ignore_and_reporting(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    let (_alice, alice_cookie, alice_csrf) = seed_user(&pool, "alice", REGISTERED_GROUP_ID).await;
    let (_bob, bob_cookie, bob_csrf) = seed_user(&pool, "bob", REGISTERED_GROUP_ID).await;
    let (_charlie, charlie_cookie, charlie_csrf) =
        seed_user(&pool, "charlie", REGISTERED_GROUP_ID).await;

    // 1. Alice starts PM thread with Bob
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/messages/new")
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&recipients=bob&subject=Private+Plan&body_raw=SECRET+BEFORE+CHARLIE+JOINED"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let loc = res
        .headers()
        .get(header::LOCATION)
        .expect("loc")
        .to_str()
        .expect("str")
        .to_string();
    let conv_id: i64 = loc
        .rsplit('/')
        .next()
        .expect("id")
        .parse()
        .expect("conv_id");

    // 2. Alice adds Charlie (setting joined_at_pm_id fence) and posts a new reply
    let add_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/messages/{conv_id}/participants"))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={alice_csrf}&username=charlie")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(add_res.status(), StatusCode::SEE_OTHER);

    let reply_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/messages/{conv_id}"))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&body_raw=AFTER+CHARLIE+JOINED"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(reply_res.status(), StatusCode::SEE_OTHER);

    // 3. Charlie sees AFTER message, NEVER sees SECRET BEFORE message
    let charlie_view = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/messages/{conv_id}"))
                .header(header::COOKIE, charlie_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(charlie_view.status(), StatusCode::OK);
    let charlie_body = body_text(charlie_view).await;
    assert!(charlie_body.contains("AFTER CHARLIE JOINED"));
    assert!(!charlie_body.contains("SECRET BEFORE CHARLIE JOINED"));

    // 4. Alice creates label & applies it to conversation
    let lbl_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/messages/labels")
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={alice_csrf}&name=Work")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(lbl_res.status(), StatusCode::SEE_OTHER);
    let label_id: i64 = sqlx::query_scalar("SELECT id FROM pm_labels WHERE name = 'Work'")
        .fetch_one(&pool)
        .await
        .expect("label");

    let apply_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/messages/{conv_id}/labels"))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&label_id={label_id}"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(apply_res.status(), StatusCode::SEE_OTHER);

    let folder_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/messages?label={label_id}"))
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert!(body_text(folder_res).await.contains("Private Plan"));

    // 5. Charlie reports the visible PM message
    let after_msg_id: i64 = sqlx::query_scalar(
        "SELECT id FROM pm_messages WHERE conversation_id = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(conv_id)
    .fetch_one(&pool)
    .await
    .expect("msg");
    let rpt_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/messages/{conv_id}/report"))
                .header(header::COOKIE, charlie_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={charlie_csrf}&message_id={after_msg_id}&reason=Spam+check"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(rpt_res.status(), StatusCode::SEE_OTHER);
    let rpt_cnt: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM reports WHERE target_type = 'pm_message' AND target_id = $1",
    )
    .bind(after_msg_id)
    .fetch_one(&pool)
    .await
    .expect("cnt");
    assert_eq!(rpt_cnt, 1);

    // 6. Bob ignores Alice -> Alice cannot start a new PM to Bob
    let ign_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/users/{}/ignore", _alice.id))
                .header(header::COOKIE, bob_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={bob_csrf}")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(ign_res.status(), StatusCode::SEE_OTHER);

    let blocked_pm = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/messages/new")
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&recipients=bob&subject=Blocked&body_raw=Should+Fail"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(blocked_pm.status(), StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn polls_creation_voting_change_vote_and_restricted_board_isolation(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "General", "general", 1)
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

    // Private profile with no guest/registered access
    let priv_prof = AdminRepo::create_permission_profile(&pool, "StaffOnly")
        .await
        .expect("prof");
    let priv_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        priv_prof.id,
        "Private",
        "private",
        "",
        2,
        true,
    )
    .await
    .expect("priv");

    let (alice, alice_cookie, alice_csrf) = seed_user(&pool, "alice", REGISTERED_GROUP_ID).await;
    let (_bob, bob_cookie, bob_csrf) = seed_user(&pool, "bob", REGISTERED_GROUP_ID).await;
    let (_admin, admin_cookie, admin_csrf) = seed_user(&pool, "admin", GroupId(1)).await;

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 1. Alice creates a multi-choice poll topic on public board
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/boards/{}/new-topic", pub_board.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&title=Best+Language&body_raw=Vote+below&poll_question=Pick+up+to+2&poll_choices=Rust%0APostgres%0AGo&poll_max_votes=2&poll_change_vote=1&poll_hide_results_mode=after_vote"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let poll_id: i64 =
        sqlx::query_scalar("SELECT poll_id FROM topics WHERE title = 'Best Language'")
            .fetch_one(&pool)
            .await
            .expect("poll_id");
    let pv = PollRepo::get_poll_view(&pool, poll_id, None)
        .await
        .expect("view")
        .expect("exists");
    let c1 = pv.choices[0].id;
    let c2 = pv.choices[1].id;
    let c3 = pv.choices[2].id;

    // 2. Bob votes for choice 1, then changes vote to choices 1 & 2
    let v1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/polls/{poll_id}/vote"))
                .header(header::COOKIE, bob_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={bob_csrf}&choice_id={c1}")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(v1.status(), StatusCode::SEE_OTHER);

    // Selecting 3 choices exceeds max_votes=2 -> BadRequest
    let v_too_many = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/polls/{poll_id}/vote"))
                .header(header::COOKIE, bob_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={bob_csrf}&choice_id={c1}&choice_id={c2}&choice_id={c3}"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(v_too_many.status(), StatusCode::BAD_REQUEST);

    // Changing vote to c2 & c3 succeeds
    let v2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/polls/{poll_id}/vote"))
                .header(header::COOKIE, bob_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={bob_csrf}&choice_id={c2}&choice_id={c3}"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(v2.status(), StatusCode::SEE_OTHER);

    // 3. Admin creates poll on restricted board; Alice (no board.view) gets 404 voting on it
    let priv_topic = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/boards/{}/new-topic", priv_board.id))
                .header(header::COOKIE, admin_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&title=Secret+Poll&body_raw=Secret&poll_question=SecretQ&poll_choices=Yes%0ANo"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(priv_topic.status(), StatusCode::SEE_OTHER);
    let priv_poll_id: i64 = sqlx::query_scalar("SELECT poll_id FROM topics WHERE board_id = $1")
        .bind(priv_board.id)
        .fetch_one(&pool)
        .await
        .expect("priv poll");
    let priv_c1: i64 = sqlx::query_scalar("SELECT id FROM poll_choices WHERE poll_id = $1 LIMIT 1")
        .bind(priv_poll_id)
        .fetch_one(&pool)
        .await
        .expect("c1");

    let unauth_vote = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/polls/{priv_poll_id}/vote"))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&choice_id={priv_c1}"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(unauth_vote.status(), StatusCode::NOT_FOUND);
    let _ = (alice.id, PermissionEffect::Allow);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn rich_profiles_custom_fields_settings_and_session_revocation(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let field = ProfileRepo::create_field(
        &pool,
        "website",
        "Website",
        "Personal site",
        "text",
        serde_json::json!([]),
        true,
        false,
        "user",
        1,
    )
    .await
    .expect("field");

    let (alice, alice_cookie, alice_csrf) = seed_user(&pool, "alice", REGISTERED_GROUP_ID).await;

    // Create a second active session for Alice that must be revoked when she changes password
    let second_tok = "alice-second-session-token";
    UserRepo::create_session(
        &pool,
        &sha256_bytes(second_tok),
        alice.user_id(),
        &[9u8; 32],
        false,
        false,
        None,
        "second-device",
        chrono::Utc::now() + chrono::Duration::hours(2),
        chrono::Utc::now() + chrono::Duration::days(7),
    )
    .await
    .expect("second session");

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 0. Unset avatar_url must render empty string, never literal "None" (HTML5 type="url" blocker).
    let prof_get = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings/profile")
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(prof_get.status(), StatusCode::OK);
    let prof_form_html = body_text(prof_get).await;
    assert!(prof_form_html.contains(r#"name="avatar_url" value="""#));
    assert!(!prof_form_html.contains(r#"name="avatar_url" value="None""#));

    // 1. Update profile + custom field + signature
    let prof_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/profile")
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&display_name=Alice+Wonder&custom_title=Rustacean&signature_raw=**SigLine**&signature_format=markdown&cf_{}=https%3A%2F%2Fexample.org",
                    field.id
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(prof_post.status(), StatusCode::SEE_OTHER);

    // View public rich profile
    let prof_view = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/users/{}-alice", alice.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(prof_view.status(), StatusCode::OK);
    let prof_html = body_text(prof_view).await;
    assert!(prof_html.contains("Alice Wonder"));
    assert!(prof_html.contains("Rustacean"));
    assert!(prof_html.contains("https://example.org"));
    assert!(prof_html.contains("<strong>SigLine</strong>"));

    // 2. Switch user theme preference to retro-bbs + amber-crt
    let pref_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/preferences")
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&theme_id=retro-bbs&color_scheme=amber-crt&timezone=UTC&default_post_format=markdown"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(pref_post.status(), StatusCode::SEE_OTHER);

    let index_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, alice_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let index_html = body_text(index_res).await;
    assert!(index_html.contains("data-theme-id=\"retro-bbs\""));
    assert!(index_html.contains("data-color-scheme=\"amber-crt\""));

    // 3. Change password -> revokes other session automatically
    let pw_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/account")
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&action=password&current_password=forum-test-pass-123&new_password=brand-new-strong-pass-456"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(pw_post.status(), StatusCode::OK);

    let still_exists = UserRepo::get_active_session_by_hash(&pool, &sha256_bytes(second_tok))
        .await
        .expect("check");
    assert!(still_exists.is_none());
}
