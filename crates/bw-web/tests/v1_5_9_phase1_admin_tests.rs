//! Phase 1 (`v1.5.9`) Admin Foundation, Complete CRUD, Maintenance Mode, Q&A Anti-Spam,
//! Unified Control Tower & Scheduled DB Maintenance integration tests (`BP-045`–`BP-050`).

use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GroupId, PasswordScheme, REGISTERED_GROUP_ID,
};
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::jobs::JobsRepo;
use bw_db::settings::SettingsRepo;
use bw_db::social::PrefixRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_db::v159_admin::AdminControlRepo;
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
    cfg.security.register_min_submit_seconds = 0;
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
    let pw = Zeroizing::new("v159-test-secret-pass-99".to_string());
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
    let raw_tok = format!("tok-v159-{username}");
    let csrf_secret = [88_u8; 32];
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
async fn bp045_bp046_admin_nav_parity_crud_matrix_and_user_controls(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let (admin, admin_cookie, admin_csrf) =
        seed_user(&pool, "admin_p1", "Admin P1", GroupId(1)).await;
    let (member, member_cookie, _member_csrf) =
        seed_user(&pool, "member_p1", "Member P1", REGISTERED_GROUP_ID).await;

    let cat = ForumRepo::create_category(&pool, "Phase 1 Cat", "phase-1-cat", 1)
        .await
        .expect("cat");
    let board1 = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "General",
        "general",
        "Desc",
        1,
        true,
    )
    .await
    .expect("b1");
    let board2 = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Archive",
        "archive",
        "Dest",
        2,
        true,
    )
    .await
    .expect("b2");
    let prefix = PrefixRepo::create_prefix(&pool, "Solved", "solved", "", Some("#22aa66"), 1)
        .await
        .expect("prefix");
    PrefixRepo::set_board_prefixes(&pool, BoardId(board1.id), &[prefix.id])
        .await
        .expect("set prefix");

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 1. BP-045: All 12 admin pages render Feature Packs & Announcements from partials/admin_nav.html
    for path in [
        "/admin",
        "/admin/features",
        "/admin/settings",
        "/admin/boards",
        "/admin/announcements",
        "/admin/permissions",
        "/admin/users",
        "/admin/fields",
        "/admin/themes",
        "/admin/plugins",
        "/admin/webhooks",
        "/admin/maintenance",
    ] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header(header::COOKIE, &admin_cookie)
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("res");
        assert_eq!(
            res.status(),
            StatusCode::OK,
            "admin page {path} must return 200"
        );
        let html = body_text(res).await;
        assert!(
            html.contains("/admin/features") && html.contains("/admin/announcements"),
            "admin page {path} must include unified partials/admin_nav.html"
        );
    }

    // 2. BP-045: /admin/boards pre-checks assigned prefixes
    let boards_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin/boards")
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let boards_html = body_text(boards_res).await;
    assert!(
        boards_html.contains(&format!("value=\"{}\" checked", prefix.id)),
        "assigned prefix must render checked on /admin/boards"
    );

    // 3. BP-045: /admin/themes rejects invalid color scheme server-side
    let bad_scheme = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/themes/settings")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&theme_default_id=default&theme_default_color_scheme=nonexistent_scheme"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(bad_scheme.status(), StatusCode::BAD_REQUEST);

    // 4. BP-046: Category rename, board delete-with-move, group/matrix batch save, Force Logout
    let (_, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board1.id),
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Move Me".to_string(),
            slug: "move-me".to_string(),
            body_raw: "Body".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            prefix_id: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    let del_board = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/admin/boards/{}/delete", board1.id))
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&move_topics_to={}",
                    board2.id
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(del_board.status(), StatusCode::SEE_OTHER);
    let moved_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM topics WHERE board_id = $1")
        .bind(board2.id)
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(moved_count, 1);

    // Visual matrix batch save
    let matrix_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/permissions/matrix/global")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&perm_{}__pm.use=deny",
                    REGISTERED_GROUP_ID.0
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(matrix_res.status(), StatusCode::SEE_OTHER);

    // Force logout revokes member's active session immediately
    let fl_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/admin/users/{}/force-logout", member.id))
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={admin_csrf}")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(fl_res.status(), StatusCode::SEE_OTHER);
    let sess_left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE user_id = $1")
        .bind(member.id)
        .fetch_one(&pool)
        .await
        .expect("sess left");
    assert_eq!(sess_left, 0);

    // Verify member cookie is now unauthenticated
    let after_fl = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings/profile")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(after_fl.status(), StatusCode::SEE_OTHER);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn bp047_bp048_bp049_bp050_maintenance_gate_qa_control_tower_and_schedules(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let (_admin, admin_cookie, admin_csrf) =
        seed_user(&pool, "admin_ct", "Admin CT", GroupId(1)).await;
    let (_member, member_cookie, _m_csrf) =
        seed_user(&pool, "member_ct", "Member CT", REGISTERED_GROUP_ID).await;

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state.clone());

    // 1. BP-047: Enable Maintenance Mode -> guest & regular member get 503 + Retry-After, admin keeps 200 + banner
    SettingsRepo::set_raw(
        &pool,
        "site.maintenance_mode",
        serde_json::json!(true),
        None,
    )
    .await
    .expect("maint on");
    SettingsRepo::set_raw(
        &pool,
        "site.maintenance_message",
        serde_json::json!("Upgrading database hardware"),
        None,
    )
    .await
    .expect("maint msg");
    state.invalidate_metadata_cache();

    let guest_503 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(guest_503.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(guest_503.headers().contains_key(header::RETRY_AFTER));
    let body_503 = body_text(guest_503).await;
    assert!(body_503.contains("Upgrading database hardware"));

    let member_503 = app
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
    assert_eq!(member_503.status(), StatusCode::SERVICE_UNAVAILABLE);

    let health_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/healthz")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(health_ok.status(), StatusCode::OK);

    let admin_200 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(admin_200.status(), StatusCode::OK);
    let admin_html = body_text(admin_200).await;
    assert!(admin_html.contains("Maintenance Mode Active"));

    // Disable maintenance mode for registration Q&A test
    SettingsRepo::set_raw(
        &pool,
        "site.maintenance_mode",
        serde_json::json!(false),
        None,
    )
    .await
    .expect("maint off");
    SettingsRepo::set_raw(
        &pool,
        "registration.blocked_email_domains",
        serde_json::json!("mailinator.com, disposable.test"),
        None,
    )
    .await
    .expect("blocklist");
    state.invalidate_metadata_cache();

    // 2. BP-047: Anti-Spam Q&A & blocked email domain enforcement on /register
    let qa = AdminControlRepo::create_qa_challenge(&pool, "What is 2 + 2?", "4, four")
        .await
        .expect("qa");

    let reg_blocked_domain = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/register")
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "username=spammer1&email=bad@sub.mailinator.com&password=ValidPassword123!&qa_id={}&qa_answer=four",
                    qa.id
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(reg_blocked_domain.status(), StatusCode::BAD_REQUEST);

    let reg_wrong_qa = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/register")
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "username=human1&email=human1@example.org&password=ValidPassword123!&qa_id={}&qa_answer=5",
                    qa.id
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(reg_wrong_qa.status(), StatusCode::BAD_REQUEST);

    let reg_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/register")
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "username=human1&email=human1@example.org&password=ValidPassword123!&qa_id={}&qa_answer=FOUR",
                    qa.id
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert!(
        reg_ok.status() == StatusCode::OK
            || reg_ok.status() == StatusCode::CREATED
            || reg_ok.status() == StatusCode::SEE_OTHER,
        "valid Q&A answer must succeed, got {}",
        reg_ok.status()
    );

    // 3. BP-048 / BP-049 / BP-050: Control Tower actions + scheduled tasks Run Now + DB ANALYZE + Retry Dead Jobs
    let dead_job = JobsRepo::enqueue(&pool, "mail.send", serde_json::json!({}), 1, None, 1)
        .await
        .expect("enqueue");
    sqlx::query("UPDATE jobs SET status = 'dead', last_error = 'boom' WHERE id = $1")
        .bind(dead_job.id)
        .execute(&pool)
        .await
        .expect("mark dead");

    let retry_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/maintenance/jobs/retry-dead")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={admin_csrf}")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(retry_res.status(), StatusCode::SEE_OTHER);
    let job_status: String = sqlx::query_scalar("SELECT status FROM jobs WHERE id = $1")
        .bind(dead_job.id)
        .fetch_one(&pool)
        .await
        .expect("status");
    assert_eq!(job_status, "pending");

    let test_storage = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/maintenance/test-storage")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={admin_csrf}")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(test_storage.status(), StatusCode::SEE_OTHER);
    let loc = test_storage
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        loc.contains("succeeded"),
        "storage test should succeed: {loc}"
    );

    let run_sched = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/maintenance/schedule/db_analyze_tables/run")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={admin_csrf}")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(run_sched.status(), StatusCode::SEE_OTHER);
    let task_status: String = sqlx::query_scalar(
        "SELECT last_status FROM scheduled_tasks WHERE task_key = 'db_analyze_tables'",
    )
    .fetch_one(&pool)
    .await
    .expect("task status");
    assert_eq!(task_status, "ok");

    // Verify /admin dashboard renders Action Needed + System Health + Recent Audit Log
    let dash = app
        .oneshot(
            Request::builder()
                .uri("/admin")
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(dash.status(), StatusCode::OK);
    let dash_html = body_text(dash).await;
    assert!(dash_html.contains("Action Needed"));
    assert!(dash_html.contains("System Health"));
    assert!(dash_html.contains("admin.schedule.run_now"));
}
