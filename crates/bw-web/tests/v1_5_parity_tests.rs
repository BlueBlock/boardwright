use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GroupId, PasswordScheme, REGISTERED_GROUP_ID,
};
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::users::{NewUserInput, UserRepo};
use bw_db::v15::LocalGifRepo;
use bw_web::auth_middleware::sha256_bytes;
use bw_web::client_ip::PeerIp;
use bw_web::config::AppConfig;
use bw_web::router::build_router;
use bw_web::state::AppState;
use bw_web::v15_handlers::parse_external_gif_response;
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
    password: &str,
    group: GroupId,
) -> (bw_db::users::UserRecord, String, String) {
    let pw = Zeroizing::new(password.to_string());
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
    let raw_tok = format!("tok-v15-{username}");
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

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn bp009_topic_ratings_voting_clearing_search_and_thread_tools_declutter(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Reviews", "reviews", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Gear Reviews",
        "gear-reviews",
        "Community reviews",
        1,
        true,
    )
    .await
    .expect("board");

    let (admin, admin_cookie, admin_csrf) =
        seed_user(&pool, "rate_admin", "v15-pass-secret-123", GroupId(1)).await;
    let (_u1, u1_cookie, u1_csrf) = seed_user(
        &pool,
        "rater_one",
        "v15-pass-secret-123",
        REGISTERED_GROUP_ID,
    )
    .await;
    let (_u2, u2_cookie, u2_csrf) = seed_user(
        &pool,
        "rater_two",
        "v15-pass-secret-123",
        REGISTERED_GROUP_ID,
    )
    .await;

    let (topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Precision Soldering Station Review".to_string(),
            slug: "precision-soldering-station-review".to_string(),
            body_raw: "Heats up in three seconds with rock-steady PID control.".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            prefix_id: None,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 1. Voting is forbidden while board ratings are disabled by default
    let denied = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/topics/{}/rate", topic.id))
                .header(header::COOKIE, &u1_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={u1_csrf}&rating=5")))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    // 2. Admin enables 1-5 star ratings for this board
    let toggle = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/admin/boards/{}/ratings", board.id))
                .header(header::COOKIE, &admin_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&enable_topic_ratings=1"
                )))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(toggle.status(), StatusCode::SEE_OTHER);

    // 3. Member 1 rates 5 stars via JSON progressive enhancement
    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/topics/{}/rate", topic.id))
                .header(header::COOKIE, &u1_cookie)
                .header(header::ACCEPT, "application/json")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={u1_csrf}&rating=5")))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(r1.status(), StatusCode::OK);
    let r1_json: serde_json::Value = serde_json::from_str(&body_text(r1).await).expect("json");
    assert_eq!(r1_json["avg"], "5.0");
    assert_eq!(r1_json["count"], 1);
    assert_eq!(r1_json["user_rating"], 5);

    // 4. Member 2 rates 3 stars -> average becomes 4.0 (2 ratings)
    let r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/topics/{}/rate", topic.id))
                .header(header::COOKIE, &u2_cookie)
                .header(header::ACCEPT, "application/json")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={u2_csrf}&rating=3")))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(r2.status(), StatusCode::OK);
    let r2_json: serde_json::Value = serde_json::from_str(&body_text(r2).await).expect("json");
    assert_eq!(r2_json["avg"], "4.0");
    assert_eq!(r2_json["count"], 2);
    assert_eq!(r2_json["user_rating"], 3);

    // 5. Board view displays compact star badge and topic view shows rating bar + Thread Tools menu
    let board_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}-{}", board.id, board.slug))
                .header(header::COOKIE, &u1_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(board_res.status(), StatusCode::OK);
    let board_html = body_text(board_res).await;
    assert!(board_html.contains("bw-rating-badge"));
    assert!(board_html.contains("4.0 (2)"));

    let topic_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-{}", topic.id, topic.slug))
                .header(header::COOKIE, &u1_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(topic_res.status(), StatusCode::OK);
    let topic_html = body_text(topic_res).await;
    assert!(topic_html.contains("data-bw-rating-bar"));
    assert!(topic_html.contains("bw-more-tools"));
    assert!(topic_html.contains("Thread Tools"));

    // 6. Structured search respects rating:>=4 operator and min_rating dropdown
    let search_hit = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/search?q=soldering+rating%3A%3E%3D4")
                .header(header::COOKIE, &u1_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(search_hit.status(), StatusCode::OK);
    assert!(
        body_text(search_hit)
            .await
            .contains("Precision Soldering Station Review")
    );

    let search_miss = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/search?q=soldering+rating%3A%3E%3D5")
                .header(header::COOKIE, &u1_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(search_miss.status(), StatusCode::OK);
    assert!(
        !body_text(search_miss)
            .await
            .contains("Precision Soldering Station Review")
    );

    let search_dropdown = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/search?min_rating=4")
                .header(header::COOKIE, &u1_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(search_dropdown.status(), StatusCode::OK);
    assert!(
        body_text(search_dropdown)
            .await
            .contains("Precision Soldering Station Review")
    );

    // 7. Member 2 clears their rating -> average returns to 5.0 (1)
    let clear = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/topics/{}/rate", topic.id))
                .header(header::COOKIE, &u2_cookie)
                .header(header::ACCEPT, "application/json")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={u2_csrf}&rating=0")))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(clear.status(), StatusCode::OK);
    let clear_json: serde_json::Value =
        serde_json::from_str(&body_text(clear).await).expect("json");
    assert_eq!(clear_json["avg"], "5.0");
    assert_eq!(clear_json["count"], 1);
    assert_eq!(clear_json["user_rating"], 0);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn bp010_per_user_ip_allowlist_self_lockout_enforcement_and_admin_clear(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let (_admin, admin_cookie, admin_csrf) =
        seed_user(&pool, "ip_admin", "v15-pass-secret-123", GroupId(1)).await;
    let (member, member_cookie, member_csrf) = seed_user(
        &pool,
        "ip_locked_user",
        "v15-pass-secret-123",
        REGISTERED_GROUP_ID,
    )
    .await;

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    let home_ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10));
    let home_peer = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 42));
    let remote_ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 55));

    // 1. Self-lockout protection blocks saving CIDRs that exclude the member's current IP
    let lockout_attempt = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/settings/account")
                .extension(PeerIp(home_ip))
                .header(header::COOKIE, &member_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={member_csrf}&action=update_ip_allowlist&allowed_login_cidrs=203.0.113.0%2F24"
                )))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(lockout_attempt.status(), StatusCode::OK);
    let lockout_html = body_text(lockout_attempt).await;
    assert!(lockout_html.contains("Self-lockout protection"));

    // 2. Saving a CIDR containing current IP succeeds
    let save_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/settings/account")
                .extension(PeerIp(home_ip))
                .header(header::COOKIE, &member_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={member_csrf}&action=update_ip_allowlist&allowed_login_cidrs=198.51.100.0%2F24"
                )))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(save_ok.status(), StatusCode::OK);
    let save_html = body_text(save_ok).await;
    assert!(save_html.contains("Saved 1 allowed login IP/CIDR"));

    // 3. Password login from an outside IP is rejected with 403 and logged in audit_log
    let blocked_login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/login")
                .extension(PeerIp(remote_ip))
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "identifier=ip_locked_user&password=v15-pass-secret-123",
                ))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(blocked_login.status(), StatusCode::FORBIDDEN);
    assert!(
        body_text(blocked_login)
            .await
            .contains("not permitted by your account IP allowlist")
    );
    let audit_hits: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_log WHERE action = 'auth.login.ip_blocked' AND target_id = $1",
    )
    .bind(member.id)
    .fetch_one(&pool)
    .await
    .expect("audit");
    assert_eq!(audit_hits, 1);

    // 4. Password login from a matching IP inside 198.51.100.0/24 succeeds
    let allowed_login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/login")
                .extension(PeerIp(home_peer))
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "identifier=ip_locked_user&password=v15-pass-secret-123",
                ))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(allowed_login.status(), StatusCode::SEE_OTHER);

    // 5. Admin sees IP Lock badge in /admin/users and can clear it in an emergency
    let admin_users = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin/users?q=ip_locked_user")
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(admin_users.status(), StatusCode::OK);
    let admin_html = body_text(admin_users).await;
    assert!(admin_html.contains("IP Lock (1)"));
    assert!(admin_html.contains("Clear IP Lock"));

    let clear_ip = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/admin/users/{}/clear-ip-allowlist", member.id))
                .header(header::COOKIE, &admin_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={admin_csrf}")))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(clear_ip.status(), StatusCode::SEE_OTHER);

    // 6. Login from remote_ip succeeds after admin emergency clear
    let unblocked_login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/login")
                .extension(PeerIp(remote_ip))
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "identifier=ip_locked_user&password=v15-pass-secret-123",
                ))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(unblocked_login.status(), StatusCode::SEE_OTHER);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn bp011_privacy_first_gif_picker_local_upload_and_external_parsers(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Lounge", "lounge", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "General",
        "general",
        "General chat",
        1,
        true,
    )
    .await
    .expect("board");
    let (_admin, admin_cookie, admin_csrf) =
        seed_user(&pool, "gif_admin", "v15-pass-secret-123", GroupId(1)).await;
    let (_member, member_cookie, _) = seed_user(
        &pool,
        "gif_member",
        "v15-pass-secret-123",
        REGISTERED_GROUP_ID,
    )
    .await;

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 1. Default off: /api/gifs/search returns 404 and composer hides GIF button
    let api_off = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/gifs/search?q=party")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(api_off.status(), StatusCode::NOT_FOUND);

    let comp_off = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}/new-topic", board.id))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(comp_off.status(), StatusCode::OK);
    assert!(!body_text(comp_off).await.contains("data-bw-gif-open"));

    // 2. Admin uploads a minimal valid 1x1 GIF via multipart
    let gif_1x1: &[u8] = &[
        0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0xFF, 0xFF,
        0xFF, 0x00, 0x00, 0x00, 0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x02,
        0x02, 0x44, 0x01, 0x00, 0x3B,
    ];
    let boundary = "----BwGifTestBoundary";
    let mut mp = Vec::new();
    mp.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\n{admin_csrf}\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\nParty Parrot\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"tags\"\r\n\r\ncelebrate, fun\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"parrot.gif\"\r\nContent-Type: image/gif\r\n\r\n"
        )
        .as_bytes(),
    );
    mp.extend_from_slice(gif_1x1);
    mp.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let upload_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/admin/gifs/upload")
                .header(header::COOKIE, &admin_cookie)
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(mp))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(upload_res.status(), StatusCode::SEE_OTHER);

    // 3. /api/gifs/search returns the local GIF and /assets/gifs/* serves it with nosniff
    let api_on = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/gifs/search?q=celebrate")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(api_on.status(), StatusCode::OK);
    let api_json: serde_json::Value = serde_json::from_str(&body_text(api_on).await).expect("json");
    assert_eq!(api_json["enabled"], true);
    assert_eq!(api_json["provider"], "local");
    let items = api_json["items"].as_array().expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["title"], "Party Parrot");
    assert_eq!(items[0]["insert_url"], "/assets/gifs/party-parrot.gif");

    let asset_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/assets/gifs/party-parrot.gif")
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(asset_res.status(), StatusCode::OK);
    assert_eq!(
        asset_res.headers().get(header::CONTENT_TYPE).expect("ok"),
        "image/gif"
    );
    assert_eq!(
        asset_res
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .expect("ok"),
        "nosniff"
    );

    // 4. Composer now displays GIF / Sticker button and dialog
    let comp_on = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}/new-topic", board.id))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(comp_on.status(), StatusCode::OK);
    let comp_html = body_text(comp_on).await;
    assert!(comp_html.contains("data-bw-gif-open"));
    assert!(comp_html.contains("bw-gif-dialog"));

    // 5. Deleting the local GIF hides the picker again
    let stored = LocalGifRepo::list(&pool, None, 10).await.expect("list");
    assert_eq!(stored.len(), 1);
    let del_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/admin/gifs/{}/delete", stored[0].id))
                .header(header::COOKIE, &admin_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={admin_csrf}")))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(del_res.status(), StatusCode::SEE_OTHER);

    let api_off_again = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/gifs/search?q=celebrate")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(api_off_again.status(), StatusCode::NOT_FOUND);

    // 6. Verify external Giphy & Tenor parsers filter to HTTPS-only media URLs
    let giphy_raw = r#"{"data":[
        {"id":"g1","title":"Nice","images":{"fixed_width_small":{"url":"https://media.giphy.com/small.gif"},"downsized_medium":{"url":"https://media.giphy.com/med.gif"}}},
        {"id":"g2","title":"Insecure","images":{"fixed_width_small":{"url":"http://insecure.example/x.gif"},"downsized_medium":{"url":"http://insecure.example/y.gif"}}}
    ]}"#;
    let giphy_items = parse_external_gif_response("giphy", giphy_raw);
    assert_eq!(giphy_items.len(), 1);
    assert_eq!(giphy_items[0]["source"], "giphy");
    assert_eq!(
        giphy_items[0]["insert_url"],
        "https://media.giphy.com/med.gif"
    );

    let tenor_raw = r#"{"results":[
        {"id":"t1","content_description":"Thumbs Up","media_formats":{"tinygif":{"url":"https://media.tenor.com/tiny.gif"},"gif":{"url":"https://media.tenor.com/full.gif"}}}
    ]}"#;
    let tenor_items = parse_external_gif_response("tenor", tenor_raw);
    assert_eq!(tenor_items.len(), 1);
    assert_eq!(tenor_items[0]["source"], "tenor");
    assert_eq!(tenor_items[0]["title"], "Thumbs Up");
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn full_composer_new_topic_renders_attachment_input_and_binds_draft_attachment(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Media", "media", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Announcements",
        "announcements",
        "Release notes",
        1,
        true,
    )
    .await
    .expect("board");
    let (_member, member_cookie, member_csrf) = seed_user(
        &pool,
        "attach_author",
        "v15-pass-secret-123",
        REGISTERED_GROUP_ID,
    )
    .await;

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 1. Full New Topic composer always exposes data-bw-composer-form and data-bw-attachment-ids
    let get_comp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}/new-topic", board.id))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(get_comp.status(), StatusCode::OK);
    let comp_html = body_text(get_comp).await;
    assert!(comp_html.contains("data-bw-composer-form"));
    assert!(comp_html.contains("data-bw-attachment-ids"));

    // 2. Upload a draft image via /composer/attachments
    let gif_1x1: &[u8] = &[
        0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0xFF, 0xFF,
        0xFF, 0x00, 0x00, 0x00, 0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x02,
        0x02, 0x44, 0x01, 0x00, 0x3B,
    ];
    let boundary = "----BwComposerAttachBoundary";
    let mut mp = Vec::new();
    mp.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\n{member_csrf}\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"banner.gif\"\r\nContent-Type: image/gif\r\n\r\n"
        )
        .as_bytes(),
    );
    mp.extend_from_slice(gif_1x1);
    mp.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let up_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/composer/attachments")
                .header(header::COOKIE, &member_cookie)
                .header("x-csrf-token", &member_csrf)
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(mp))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(up_res.status(), StatusCode::CREATED);
    let up_json: serde_json::Value = serde_json::from_str(&body_text(up_res).await).expect("json");
    let att_id = up_json["id"].as_i64().expect("att id");

    // 3. Submit New Topic with attachment_ids -> attachment binds to created post and serves 200 OK
    let post_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/boards/{}/new-topic", board.id))
                .header(header::COOKIE, &member_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={member_csrf}&title=Release+Banner&body_raw=See+image+below&attachment_ids={att_id}"
                )))
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(post_res.status(), StatusCode::SEE_OTHER);

    let bound_post_id: Option<i64> =
        sqlx::query_scalar("SELECT post_id FROM attachments WHERE id = $1")
            .bind(att_id)
            .fetch_one(&pool)
            .await
            .expect("post_id");
    assert!(
        bound_post_id.is_some(),
        "attachment must bind to new topic post"
    );

    let fetch_att = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/attachments/{att_id}"))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("ok"),
        )
        .await
        .expect("ok");
    assert_eq!(fetch_att.status(), StatusCode::OK);
}
