use std::path::PathBuf;
use std::sync::atomic::Ordering;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GroupId, PasswordScheme, PostId,
    REGISTERED_GROUP_ID, TopicId,
};
use bw_db::forum::{CreateReplyInput, CreateTopicInput, ForumRepo};
use bw_db::pm::{CreatePmInput, PmRepo};
use bw_db::presence::PresenceRepo;
use bw_db::read_state::ReadStateRepo;
use bw_db::settings::SettingsRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_web::auth_middleware::sha256_bytes;
use bw_web::config::AppConfig;
use bw_web::router::build_router;
use bw_web::state::{AppState, LiveEvent};
use futures_util::StreamExt as _;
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
    let pw = Zeroizing::new("v158-test-secret-pass-99".to_string());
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
    let raw_tok = format!("tok-v158-{username}");
    let csrf_secret = [77_u8; 32];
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

#[sqlx::test(migrations = "../bw-db/migrations")]
async fn bp024_bp025_bp026_unread_divider_mark_unread_from_here_and_counts(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state.clone());

    let (alice, _alice_cookie, _alice_csrf) =
        seed_user(&pool, "alice_u", "Alice", GroupId(1)).await;
    let (bob, bob_cookie, bob_csrf) = seed_user(&pool, "bob_u", "Bob", REGISTERED_GROUP_ID).await;

    let cat = ForumRepo::create_category(&pool, "General", "general", 1)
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

    let (topic, p1) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            author_id: alice.user_id(),
            author_name_snapshot: alice.display_name.clone(),
            prefix_id: None,
            title: "Unread Ergonomics Topic".to_string(),
            slug: "unread-ergonomics-topic".to_string(),
            body_raw: "First post".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    let p2 = ForumRepo::create_reply(
        &pool,
        CreateReplyInput {
            topic_id: TopicId(topic.id),
            author_id: alice.user_id(),
            author_name_snapshot: alice.display_name.clone(),
            subject: "Re: Unread Ergonomics Topic".to_string(),
            body_raw: "Second post".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("p2");

    let p3 = ForumRepo::create_reply(
        &pool,
        CreateReplyInput {
            topic_id: TopicId(topic.id),
            author_id: alice.user_id(),
            author_name_snapshot: alice.display_name.clone(),
            subject: "Re: Unread Ergonomics Topic".to_string(),
            body_raw: "Third post".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("p3");

    // Advance Bob's read state to p1 so p2 and p3 are unread (+2)
    ReadStateRepo::advance_topic_read(&pool, bob.user_id(), TopicId(topic.id), PostId(p1.id))
        .await
        .expect("advance");

    // BP-026: board_view and /unread render +2 unread count
    let bres = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}-discussion", board.id))
                .header(header::COOKIE, &bob_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(bres.status(), StatusCode::OK);
    let bhtml = body_text(bres).await;
    assert!(
        bhtml.contains("bw-unread-count\">+2</span>"),
        "expected +2 unread count on board_view"
    );

    let ures = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/unread")
                .header(header::COOKIE, &bob_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(ures.status(), StatusCode::OK);
    let uhtml = body_text(ures).await;
    assert!(
        uhtml.contains("bw-unread-count\">+2</span>"),
        "expected +2 unread count on /unread"
    );
    assert!(
        uhtml.contains("data-bw-quick-mark-read"),
        "expected 1-click quick mark read button on /unread"
    );

    // BP-024: opening topic shows horizontal "New posts since your last visit" divider + .is-new accent
    let tres = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-unread-ergonomics-topic", topic.id))
                .header(header::COOKIE, &bob_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(tres.status(), StatusCode::OK);
    let thtml = body_text(tres).await;
    assert!(
        thtml.contains("bw-new-posts-divider")
            && thtml.contains("New posts since your last visit")
            && thtml.contains("2 new posts below"),
        "expected new-posts divider with count on topic view"
    );
    assert!(
        thtml.contains(&format!("id=\"post-{}\" class=\"bw-post is-new\"", p2.id)),
        "expected is-new class on unread post card"
    );
    assert!(
        thtml.contains("Mark Unread From Here"),
        "expected Mark Unread From Here button on post cards"
    );

    // BP-025: Bob marks unread from p3 -> rolls topic_read_state back to p2
    let mres = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/topics/{}/mark-unread", topic.id))
                .header(header::COOKIE, &bob_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::ACCEPT, "application/json")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={bob_csrf}&post_id={}", p3.id)))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(mres.status(), StatusCode::OK);
    let mjson: serde_json::Value = serde_json::from_str(&body_text(mres).await).expect("json");
    assert_eq!(mjson["ok"], true);
    assert_eq!(mjson["preceding_post_id"], p2.id);
    assert_eq!(mjson["clamped_by_cutoff"], false);

    // Jumping to unread now lands on p3!
    let jres = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}/unread", topic.id))
                .header(header::COOKIE, &bob_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(jres.status(), StatusCode::FOUND);
    let loc = jres
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        loc.ends_with(&format!("#post-{}", p3.id)),
        "expected /unread jump to land on p3, got {loc}"
    );

    // BP-026: quick 1-click mark read on /unread via JSON
    let qres = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mark-read")
                .header(header::COOKIE, &bob_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::ACCEPT, "application/json")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={bob_csrf}&scope=topics&topic_ids={}&cutoff_post_id={}",
                    topic.id, p3.id
                )))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(qres.status(), StatusCode::OK);
    let qjson: serde_json::Value = serde_json::from_str(&body_text(qres).await).expect("json");
    assert_eq!(qjson["ok"], true);
    assert_eq!(qjson["unread_badge"], "0");

    // BP-025 edge case: global Mark All Read >= p3 -> mark unread from p2 explains clamped_by_cutoff without lowering global cutoff
    ReadStateRepo::mark_all_read(&pool, bob.user_id(), PostId(p3.id))
        .await
        .expect("mark all");
    let cres = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/topics/{}/mark-unread", topic.id))
                .header(header::COOKIE, &bob_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::ACCEPT, "application/json")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={bob_csrf}&post_id={}", p2.id)))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(cres.status(), StatusCode::OK);
    let cjson: serde_json::Value = serde_json::from_str(&body_text(cres).await).expect("json");
    assert_eq!(cjson["clamped_by_cutoff"], true);
    let bob_after = UserRepo::find_by_id(&pool, bob.user_id())
        .await
        .expect("bob")
        .expect("some");
    assert_eq!(bob_after.read_cutoff_post_id, p3.id);
}

#[sqlx::test(migrations = "../bw-db/migrations")]
async fn bp027_bp028_bp029_bp030_sse_hardening_posts_after_pagination_and_catchup(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state.clone());

    let (admin, _admin_cookie, _admin_csrf) =
        seed_user(&pool, "sse_admin", "SSE Admin", GroupId(1)).await;
    let (member, member_cookie, _member_csrf) =
        seed_user(&pool, "sse_mem", "SSE Member", REGISTERED_GROUP_ID).await;

    let cat = ForumRepo::create_category(&pool, "Live", "live", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Live Board",
        "live-board",
        "",
        1,
        true,
    )
    .await
    .expect("board");

    let (topic, p1) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            prefix_id: None,
            title: "Live Thread".to_string(),
            slug: "live-thread".to_string(),
            body_raw: "Opening post".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    // BP-027: SSE anti-buffering headers, self-echo suppression, and aligned "user_alert" contract
    let sse_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/events/stream?topic_id={}", topic.id))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(sse_res.status(), StatusCode::OK);
    assert_eq!(
        sse_res
            .headers()
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok()),
        Some("no")
    );
    assert_eq!(
        sse_res
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-cache, no-transform")
    );
    let mut stream = sse_res.into_body().into_data_stream();

    // Self-echo MUST be suppressed (author_id == member.id)
    let _ = state.live_tx.send(LiveEvent::TopicReply {
        topic_id: topic.id,
        board_id: board.id,
        post_id: 9001,
        author_id: Some(member.id),
        author_name: member.display_name.clone(),
    });
    // Non-self UserAlert emits "user_alert" (fixing legacy alert_update mismatch!)
    let _ = state.live_tx.send(LiveEvent::UserAlert {
        user_id: member.id,
        kind: "mention".to_string(),
        title: "Admin mentioned you".to_string(),
        url: "/posts/1".to_string(),
    });
    let chunk = tokio::time::timeout(std::time::Duration::from_secs(3), stream.next())
        .await
        .expect("sse timeout")
        .expect("sse item")
        .expect("sse bytes");
    let frame = String::from_utf8_lossy(&chunk);
    assert!(
        frame.contains("event: user_alert") && frame.contains("Admin mentioned you"),
        "expected aligned user_alert frame (and suppressed self-echo), got: {frame}"
    );
    assert!(!frame.contains("9001"), "self-echo must not be delivered");

    // BP-028: Click-to-append in place + numbered pagination overflow preservation
    let p2 = ForumRepo::create_reply(
        &pool,
        CreateReplyInput {
            topic_id: TopicId(topic.id),
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            subject: "Re: Live Thread".to_string(),
            body_raw: "Appended reply two".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("p2");
    let p3 = ForumRepo::create_reply(
        &pool,
        CreateReplyInput {
            topic_id: TopicId(topic.id),
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            subject: "Re: Live Thread".to_string(),
            body_raw: "Overflow reply three".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("p3");

    // Simulate 19 already rendered on a 20-post page -> only 1 slot remains, p3 spills onto page 2!
    let after_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/topics/{}/posts/after/{}?page=1&rendered_count=19",
                    topic.id, p1.id
                ))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(after_res.status(), StatusCode::OK);
    let after_json: serde_json::Value =
        serde_json::from_str(&body_text(after_res).await).expect("json");
    assert_eq!(after_json["count"], 1);
    assert_eq!(after_json["last_post_id"], p2.id);
    assert_eq!(after_json["has_more_on_next_page"], true);
    let next_url = after_json["next_page_url"].as_str().unwrap_or("");
    assert!(
        next_url.contains("?page=2#post-") && next_url.contains(&p3.id.to_string()),
        "expected numbered page 2 link for overflow, got: {next_url}"
    );
    let html_frag = after_json["posts_html"].as_str().unwrap_or("");
    assert!(html_frag.contains(&format!("id=\"post-{}\"", p2.id)));

    // BP-030: /api/live/catchup returns missed replies and omits mod_queue_badge for non-staff
    let cu_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/live/catchup?topic_id={}&last_post_id={}",
                    topic.id, p1.id
                ))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(cu_res.status(), StatusCode::OK);
    let cu_json: serde_json::Value = serde_json::from_str(&body_text(cu_res).await).expect("json");
    assert_eq!(cu_json["topic"]["missed_replies"], 2);
    assert!(
        cu_json.get("mod_queue_badge").is_none(),
        "non-staff must never receive mod_queue_badge"
    );

    // BP-027 / BP-029: Admin kill switch disables SSE stream (204 No Content)
    SettingsRepo::set_raw(
        &pool,
        "live_updates.enabled",
        serde_json::json!(false),
        Some(admin.user_id()),
    )
    .await
    .expect("disable live");
    state.invalidate_metadata_cache();
    let off_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/events/stream")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(off_res.status(), StatusCode::NO_CONTENT);

    // Private Forum Mode blocks unauthenticated SSE and catchup
    SettingsRepo::set_raw(
        &pool,
        "live_updates.enabled",
        serde_json::json!(true),
        Some(admin.user_id()),
    )
    .await
    .expect("re-enable live");
    state.allow_guest_access.store(false, Ordering::Relaxed);
    state.invalidate_metadata_cache();
    let priv_sse = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/events/stream")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert!(
        priv_sse.status() == StatusCode::FOUND || priv_sse.status() == StatusCode::UNAUTHORIZED,
        "Private Forum Mode must block unauthenticated SSE, got {}",
        priv_sse.status()
    );
}

#[sqlx::test(migrations = "../bw-db/migrations")]
async fn bp032_bp033_bp035_bp036_bp037_popovers_fragments_presence_and_mod_badge(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state.clone());

    let (admin, admin_cookie, _admin_csrf) =
        seed_user(&pool, "staff_a", "Staff Admin", GroupId(1)).await;
    let (member, member_cookie, member_csrf) =
        seed_user(&pool, "reg_m", "Regular Member", REGISTERED_GROUP_ID).await;
    let (outsider, outsider_cookie, _outsider_csrf) =
        seed_user(&pool, "out_m", "Outsider", REGISTERED_GROUP_ID).await;

    // BP-036: Verify idle ?partial=1 on /who and /api/presence/panel DO NOT extend online_presence.last_seen_at!
    PresenceRepo::record_member_presence(&pool, member.user_id(), false, "who", None, None)
        .await
        .expect("presence");
    let old_ts = chrono::Utc::now() - chrono::Duration::minutes(5);
    sqlx::query("UPDATE online_presence SET last_seen_at = $2 WHERE user_id = $1")
        .bind(member.id)
        .bind(old_ts)
        .execute(&pool)
        .await
        .expect("backdate");
    state.clear_presence_throttle(&format!("u:{}", member.id));

    let who_partial = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/who?partial=1&filter=all")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(who_partial.status(), StatusCode::OK);
    let who_html = body_text(who_partial).await;
    assert!(who_html.contains("Members Online"));

    let panel_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/presence/panel?scope=index")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(panel_res.status(), StatusCode::OK);

    let after_ts: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT last_seen_at FROM online_presence WHERE user_id = $1")
            .bind(member.id)
            .fetch_one(&pool)
            .await
            .expect("ts");
    assert_eq!(
        after_ts.timestamp(),
        old_ts.timestamp(),
        "polling /who?partial=1 or /api/presence/panel must NOT advance last_seen_at"
    );

    // BP-032 & BP-035: PM conversation popover + /messages/{id}/after/{last} participant isolation
    let (conv_id, msg1, _) = PmRepo::create_conversation(
        &pool,
        CreatePmInput {
            sender_id: admin.user_id(),
            sender_name_snapshot: &admin.display_name,
            recipient_ids: &[member.user_id()],
            subject: "Secret PM Thread".to_string().as_str(),
            body_raw: "Hello member".to_string().as_str(),
            body_format: BodyFormat::Markdown,
            body_html_cache: "<p>Hello member</p>",
            ip_addr: None,
        },
    )
    .await
    .expect("pm");

    let pm_pop = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/messages?popover=1")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(pm_pop.status(), StatusCode::OK);
    assert!(body_text(pm_pop).await.contains("Secret PM Thread"));

    // Outsider cannot read /messages/{id}/after/0
    let pm_idor = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/messages/{conv_id}/after/0"))
                .header(header::COOKIE, &outsider_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(pm_idor.status(), StatusCode::NOT_FOUND);
    let _ = outsider;

    // Member CAN read /messages/{id}/after/0
    let pm_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/messages/{conv_id}/after/0"))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(pm_ok.status(), StatusCode::OK);
    let pm_json: serde_json::Value = serde_json::from_str(&body_text(pm_ok).await).expect("json");
    assert_eq!(pm_json["last_msg_id"], msg1);

    // BP-032: Alerts popover + JSON mark-all-read
    let notif_pop = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/notifications?popover=1")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(notif_pop.status(), StatusCode::OK);
    assert!(body_text(notif_pop).await.contains("Mark all read"));

    let notif_read = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/notifications/read")
                .header(header::COOKIE, &member_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::ACCEPT, "application/json")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={member_csrf}")))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(notif_read.status(), StatusCode::OK);

    // BP-037: Staff SSE receives ModQueueUpdate; regular member does not
    let staff_sse = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/events/stream")
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(staff_sse.status(), StatusCode::OK);
    let mut staff_stream = staff_sse.into_body().into_data_stream();

    let _ = state.live_tx.send(LiveEvent::ModQueueUpdate {
        delta: 1,
        kind: "post_report".to_string(),
    });
    let chunk = tokio::time::timeout(std::time::Duration::from_secs(3), staff_stream.next())
        .await
        .expect("timeout")
        .expect("item")
        .expect("bytes");
    let frame = String::from_utf8_lossy(&chunk);
    assert!(
        frame.contains("event: mod_queue") && frame.contains("post_report"),
        "expected mod_queue frame for staff, got: {frame}"
    );
}

#[sqlx::test(migrations = "../bw-db/migrations")]
async fn bp039_composable_feature_packs_and_three_tier_gating(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state.clone());

    let (_admin, admin_cookie, admin_csrf) =
        seed_user(&pool, "feat_admin", "Feature Admin", GroupId(1)).await;
    let (_member, member_cookie, member_csrf) =
        seed_user(&pool, "feat_mem", "Feature Member", REGISTERED_GROUP_ID).await;

    // Non-admin is forbidden from /admin/features
    let forbid = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin/features")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(forbid.status(), StatusCode::FORBIDDEN);

    // Admin loads /admin/features with packs, searchable catalog, and summary
    let get_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin/features")
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(get_res.status(), StatusCode::OK);
    let html = body_text(get_res).await;
    assert!(html.contains("Live &amp; Dynamic Experience"));
    assert!(html.contains("Rich Media &amp; Visual Authoring"));
    assert!(html.contains("Active Configuration Summary"));
    assert!(html.contains("data-bw-feat-search"));

    // Admin saves configuration disabling live_updates, visual_composer, saved_searches, ip_allowlist
    // while enabling both Private Forum Mode + ActivityPub Federation -> flags conflict callout!
    let post_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/features")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::ACCEPT, "application/json")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&feature=site.private_forum_mode&feature=federation.enabled"
                )))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(post_res.status(), StatusCode::OK);
    let post_json: serde_json::Value =
        serde_json::from_str(&body_text(post_res).await).expect("json");
    assert_eq!(post_json["ok"], true);
    let callouts_str = post_json["callouts"].to_string();
    assert!(
        callouts_str.contains("conflict.private_federation"),
        "expected Private Forum + Federation conflict callout, got: {callouts_str}"
    );

    // 3-tier gating: /settings/preferences hides Live Updates & Default Editor Mode!
    let pref_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings/preferences")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(pref_res.status(), StatusCode::OK);
    let pref_html = body_text(pref_res).await;
    assert!(!pref_html.contains("name=\"live_updates_mode\""));
    assert!(!pref_html.contains("name=\"composer_mode\""));

    // 3-tier gating: disabled /search/save returns 404
    let save_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/search/save")
                .header(header::COOKIE, &member_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={member_csrf}&label=Test&query_text=foo"
                )))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(save_res.status(), StatusCode::NOT_FOUND);
}
