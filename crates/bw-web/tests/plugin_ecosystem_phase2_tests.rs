//! Optional Plugin Ecosystem — Phase 2 Integration & Regression Tests
//! (`PLG-003` Classifieds Board Mode, `PLG-004` Downloads & Resource Directory).

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GUEST_GROUP_ID, GroupId, PasswordScheme,
    REGISTERED_GROUP_ID, TopicId,
};
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::pool::run_plugin_migrations;
use bw_db::settings::SettingsRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_plugins::classifieds::{ClassifiedsRepo, UpsertListingInput};
use bw_plugins::downloads::DownloadsRepo;
use bw_web::auth_middleware::sha256_bytes;
use bw_web::config::AppConfig;
use bw_web::router::build_router;
use bw_web::state::AppState;
use bw_web::worker::execute_scheduled_task_key;
use sqlx::PgPool;
use tower::ServiceExt as _;
use zeroize::Zeroizing;

async fn setup_env(pool: &PgPool) -> (AppState, Router, tempfile::TempDir) {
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
    let state = AppState::build(cfg, pool.clone(), None, true).expect("state");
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
        &Zeroizing::new("PluginP2Pass123!".to_string()),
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
    let raw_tok = format!("tok-plg2-{username}");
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

async fn body_str(res: axum::response::Response) -> String {
    String::from_utf8_lossy(
        &to_bytes(res.into_body(), 2 * 1024 * 1024)
            .await
            .expect("bytes"),
    )
    .into_owned()
}

/// Builds a minimal valid JPEG containing an APP1 EXIF/GPS segment with marker text.
fn synthetic_jpeg_with_gps_exif() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0xFF, 0xD8]); // SOI
    // APP1 EXIF segment containing synthetic GPS payload
    let exif_payload = b"Exif\0\0GPS_COORDS_37.7749N_122.4194W";
    let seg_len = u16::try_from(exif_payload.len() + 2).expect("len");
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&seg_len.to_be_bytes());
    out.extend_from_slice(exif_payload);
    // SOS + minimal scan bytes + EOI
    out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x04, 0x01, 0x02, 0xFF, 0xD9]);
    out
}

fn build_multipart_body(
    boundary: &str,
    fields: &[(&str, &str)],
    files: &[(&str, &str, &str, &[u8])],
) -> Vec<u8> {
    let mut buf = Vec::new();
    for (k, v) in fields {
        buf.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        buf.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").as_bytes(),
        );
    }
    for (field_name, filename, content_type, data) in files {
        buf.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        buf.extend_from_slice(
            format!(
                "Content-Disposition: form-data; name=\"{field_name}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
            )
            .as_bytes(),
        );
        buf.extend_from_slice(data);
        buf.extend_from_slice(b"\r\n");
    }
    buf.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    buf
}

#[sqlx::test(migrations = "../bw-db/migrations")]
async fn plg_003_classifieds_lifecycle_filters_sold_autolock_and_expiry_sweep(pool: PgPool) {
    let (state, app, _tmp) = setup_env(&pool).await;
    let (admin, admin_cookie, admin_csrf) = seed_user(&pool, "clsadmin", GroupId(1)).await;
    let (seller, seller_cookie, seller_csrf) =
        seed_user(&pool, "seller1", REGISTERED_GROUP_ID).await;
    let (_other, other_cookie, other_csrf) = seed_user(&pool, "buyer2", REGISTERED_GROUP_ID).await;

    let cat = ForumRepo::create_category(&pool, "Marketplace", "marketplace", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Buy & Sell",
        "buy-sell",
        "Member classifieds",
        1,
        true,
    )
    .await
    .expect("board");

    // Disabled by default -> /plugins/classifieds returns 404
    assert!(!state.is_plugin_enabled("classifieds").await);
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/classifieds")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // Enable plugin + designate board as Classifieds board via admin endpoint
    SettingsRepo::set_raw(
        &pool,
        "plugin.classifieds.enabled",
        serde_json::json!(true),
        Some(admin.user_id()),
    )
    .await
    .expect("enable");

    let board_cfg_form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_csrf", &admin_csrf)
        .append_pair("board_id", &board.id.to_string())
        .append_pair("enabled", "1")
        .append_pair("default_currency", "USD")
        .append_pair("default_expiry_days", "30")
        .append_pair("auto_lock_on_sold", "1")
        .finish();
    let cfg_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/plugins/classifieds/boards/update")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(board_cfg_form))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(cfg_res.status(), StatusCode::SEE_OTHER);

    // Composer shows classifieds fieldset
    let comp_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/boards/{}/new-topic", board.id))
                .header(header::COOKIE, &seller_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(comp_res.status(), StatusCode::OK);
    assert!(
        body_str(comp_res)
            .await
            .contains("Classifieds Listing Details")
    );

    // Seller creates a structured For Sale topic
    let create_form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_csrf", &seller_csrf)
        .append_pair("title", "Vintage Mechanical Keyboard")
        .append_pair("body_raw", "Clean Model M keyboard in great working shape.")
        .append_pair("classified_status", "for_sale")
        .append_pair("classified_price", "125.50")
        .append_pair("classified_currency", "USD")
        .append_pair("classified_condition", "Used - Excellent")
        .append_pair("classified_location", "Austin, TX")
        .append_pair("classified_expiry_days", "14")
        .finish();
    let post_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/boards/{}/new-topic", board.id))
                .header(header::COOKIE, &seller_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(create_form))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(post_res.status(), StatusCode::SEE_OTHER);

    let topic_id: i64 =
        sqlx::query_scalar("SELECT id FROM topics WHERE board_id = $1 ORDER BY id DESC LIMIT 1")
            .bind(board.id)
            .fetch_one(&pool)
            .await
            .expect("topic_id");

    // Board view renders price + status pill and filters cleanly
    let bv_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/boards/{}-buy-sell?classified_status=for_sale",
                    board.id
                ))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    let bv_html = body_str(bv_res).await;
    assert!(bv_html.contains("$125.50 USD"));
    assert!(bv_html.contains("For Sale"));
    assert!(bv_html.contains("Austin, TX"));

    // Unrelated user cannot mutate listing status (403 Forbidden)
    let bad_status = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/plugins/classifieds/topics/{topic_id}/status"))
                .header(header::COOKIE, &other_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={other_csrf}&status=sold")))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(bad_status.status(), StatusCode::FORBIDDEN);

    // Seller marks listing Sold -> status updates AND auto-locks topic!
    let sold_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/plugins/classifieds/topics/{topic_id}/status"))
                .header(header::COOKIE, &seller_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={seller_csrf}&status=sold")))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(sold_res.status(), StatusCode::SEE_OTHER);

    let topic = ForumRepo::get_topic(&pool, TopicId(topic_id))
        .await
        .expect("get")
        .expect("exists");
    assert!(topic.is_locked, "auto_lock_on_sold must lock topic");

    let dir_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/classifieds?status=sold")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    let dir_html = body_str(dir_res).await;
    assert!(dir_html.contains("bw-classified-sold"));
    assert!(dir_html.contains("Vintage Mechanical Keyboard"));

    // Test expiry sweep: create a soon-expiring listing (24h) and a past-due listing (-1h)
    let (soon_topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: seller.user_id(),
            author_name_snapshot: seller.display_name.clone(),
            title: "Expiring Soon Item".to_string(),
            slug: "expiring-soon-item".to_string(),
            body_raw: "Details".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("soon");
    ClassifiedsRepo::upsert_listing(
        &pool,
        UpsertListingInput {
            topic_id: TopicId(soon_topic.id),
            board_id: BoardId(board.id),
            status: "for_sale",
            price_cents: Some(5000),
            currency: "USD",
            location: "Seattle",
            item_condition: "New",
            expires_in_days: Some(1),
        },
    )
    .await
    .expect("listing");

    let (past_topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: seller.user_id(),
            author_name_snapshot: seller.display_name.clone(),
            title: "Past Due Item".to_string(),
            slug: "past-due-item".to_string(),
            body_raw: "Details".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("past");
    ClassifiedsRepo::upsert_listing(
        &pool,
        UpsertListingInput {
            topic_id: TopicId(past_topic.id),
            board_id: BoardId(board.id),
            status: "for_sale",
            price_cents: Some(1000),
            currency: "USD",
            location: "Denver",
            item_condition: "Used - Good",
            expires_in_days: Some(1),
        },
    )
    .await
    .expect("past listing");
    sqlx::query(
        "UPDATE plg_classifieds_listings SET expires_at = NOW() - INTERVAL '1 hour' WHERE topic_id = $1",
    )
    .bind(past_topic.id)
    .execute(&pool)
    .await
    .expect("backdate");

    let sweep_msg = execute_scheduled_task_key(&state, "classifieds_expiry_sweep")
        .await
        .expect("sweep");
    assert!(sweep_msg.contains("expired 1"), "got: {sweep_msg}");
    assert!(sweep_msg.contains("sent 1"), "got: {sweep_msg}");

    let past_rec = ClassifiedsRepo::get_listing(&pool, TopicId(past_topic.id))
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(past_rec.status, "expired");

    let reminder_cnt: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM notifications WHERE user_id = $1 AND kind = 'classifieds_expiring' AND target_id = $2",
    )
    .bind(seller.id)
    .bind(soon_topic.id)
    .fetch_one(&pool)
    .await
    .expect("notif count");
    assert_eq!(reminder_cnt, 1);

    // Private Forum Mode blocks guests from /plugins/classifieds
    state.allow_guest_access.store(false, Ordering::Relaxed);
    let guest_priv = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/classifieds")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert!(matches!(
        guest_priv.status(),
        StatusCode::FOUND | StatusCode::SEE_OTHER
    ));
}

#[sqlx::test(migrations = "../bw-db/migrations")]
async fn plg_004_downloads_versions_screenshots_exif_strip_linked_topic_and_rbac(pool: PgPool) {
    let (state, app, _tmp) = setup_env(&pool).await;
    let (admin, _admin_cookie, _admin_csrf) = seed_user(&pool, "dladmin", GroupId(1)).await;
    let (_member, member_cookie, member_csrf) =
        seed_user(&pool, "dlmember", REGISTERED_GROUP_ID).await;

    let cat = ForumRepo::create_category(&pool, "Resources", "resources", 1)
        .await
        .expect("cat");
    let public_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Firmware Releases",
        "firmware-releases",
        "Linked discussions",
        1,
        true,
    )
    .await
    .expect("public board");

    let restricted_profile_id: i64 = sqlx::query_scalar(
        "INSERT INTO permission_profiles (name) VALUES ('members_only_dl') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("profile");
    sqlx::query(
        "INSERT INTO board_permissions (profile_id, group_id, permission_key, effect)
         VALUES ($1, $2, 'board.view', 'deny'), ($1, $3, 'board.view', 'allow'), ($1, $3, 'topic.create', 'allow')
         ON CONFLICT (profile_id, group_id, permission_key) DO UPDATE SET effect = EXCLUDED.effect",
    )
    .bind(restricted_profile_id)
    .bind(GUEST_GROUP_ID.0)
    .bind(REGISTERED_GROUP_ID.0)
    .execute(&pool)
    .await
    .expect("perms");
    let private_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        restricted_profile_id,
        "Beta Builds",
        "beta-builds",
        "Members only downloads",
        2,
        true,
    )
    .await
    .expect("private board");

    // Disabled by default -> 404
    assert!(!state.is_plugin_enabled("downloads").await);
    let disabled_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/downloads")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(disabled_res.status(), StatusCode::NOT_FOUND);

    // Enable downloads plugin and create both categories
    SettingsRepo::set_raw(
        &pool,
        "plugin.downloads.enabled",
        serde_json::json!(true),
        Some(admin.user_id()),
    )
    .await
    .expect("enable");

    let pub_cat = DownloadsRepo::create_category(
        &pool,
        "Firmware",
        "firmware",
        "Public firmware",
        Some(BoardId(public_board.id)),
        1,
    )
    .await
    .expect("pub cat");
    let priv_cat = DownloadsRepo::create_category(
        &pool,
        "Members Beta",
        "members-beta",
        "Restricted beta builds",
        Some(BoardId(private_board.id)),
        2,
    )
    .await
    .expect("priv cat");

    // Member uploads a resource with an EXIF-laden JPEG screenshot to the public category
    let boundary = "----BwTestBoundary12345";
    let payload_file = b"FIRMWARE-IMAGE-V1-BYTES";
    let gps_jpeg = synthetic_jpeg_with_gps_exif();
    let mp_body = build_multipart_body(
        boundary,
        &[
            ("_csrf", &member_csrf),
            ("category_id", &pub_cat.id.to_string()),
            ("title", "OpenThermostat FW"),
            ("tagline", "Local-only thermostat firmware"),
            (
                "description_raw",
                "## Install\nFlash via USB. <script>alert(1)</script>",
            ),
            ("version_label", "1.0.0"),
            ("changelog_raw", "- Initial release"),
        ],
        &[
            (
                "file",
                "thermostat-1.0.0.bin",
                "application/octet-stream",
                payload_file,
            ),
            ("screenshot", "preview.jpg", "image/jpeg", &gps_jpeg),
        ],
    );
    let upload_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/plugins/downloads/new")
                .header(header::COOKIE, &member_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(mp_body))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(upload_res.status(), StatusCode::SEE_OTHER);

    let resource_id: i64 =
        sqlx::query_scalar("SELECT id FROM plg_downloads_resources ORDER BY id DESC LIMIT 1")
            .fetch_one(&pool)
            .await
            .expect("res id");
    let detail = DownloadsRepo::get_resource(&pool, resource_id)
        .await
        .expect("get")
        .expect("exists");
    assert!(
        detail.discussion_topic_id.is_some(),
        "resource in linked-board category must auto-create a discussion topic"
    );
    assert!(!detail.description_html.contains("<script>"));

    // Verify screenshot had EXIF/GPS metadata stripped!
    let shots = DownloadsRepo::list_screenshots(&pool, resource_id)
        .await
        .expect("shots");
    assert_eq!(shots.len(), 1);
    let shot_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/plugins/downloads/screenshots/{}", shots[0].id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(shot_res.status(), StatusCode::OK);
    let shot_bytes = to_bytes(shot_res.into_body(), 1024 * 1024)
        .await
        .expect("bytes");
    assert!(
        !shot_bytes.windows(10).any(|w| w == b"GPS_COORDS"),
        "EXIF/GPS payload must be stripped from uploaded screenshot"
    );

    // Upload version 1.1.0 with changelog
    let v2_body = build_multipart_body(
        boundary,
        &[
            ("_csrf", &member_csrf),
            ("version_label", "1.1.0"),
            ("changelog_raw", "- Improved PID loop"),
        ],
        &[(
            "file",
            "thermostat-1.1.0.bin",
            "application/octet-stream",
            b"FIRMWARE-V1.1-NEW",
        )],
    );
    let v2_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/plugins/downloads/{resource_id}/versions"))
                .header(header::COOKIE, &member_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(v2_body))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(v2_res.status(), StatusCode::SEE_OTHER);

    let versions = DownloadsRepo::list_versions(&pool, resource_id)
        .await
        .expect("versions");
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0].version_label, "1.1.0");

    // Download latest version and verify bytes + headers + download counter increment
    let dl_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/plugins/downloads/{resource_id}/versions/{}/download",
                    versions[0].id
                ))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(dl_res.status(), StatusCode::OK);
    assert_eq!(
        dl_res
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let dl_bytes = to_bytes(dl_res.into_body(), 1024 * 1024)
        .await
        .expect("bytes");
    assert_eq!(dl_bytes.as_ref(), b"FIRMWARE-V1.1-NEW");

    let updated_detail = DownloadsRepo::get_resource(&pool, resource_id)
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(updated_detail.download_count, 1);

    // RBAC isolation: upload a resource to the members-only category -> guest gets 404!
    let priv_body = build_multipart_body(
        boundary,
        &[
            ("_csrf", &member_csrf),
            ("category_id", &priv_cat.id.to_string()),
            ("title", "Secret Beta Build"),
            ("tagline", "Members only"),
            ("description_raw", "Private notes"),
            ("version_label", "0.9.0"),
        ],
        &[(
            "file",
            "beta.bin",
            "application/octet-stream",
            b"SECRET-BETA",
        )],
    );
    let priv_up = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/plugins/downloads/new")
                .header(header::COOKIE, &member_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(priv_body))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(priv_up.status(), StatusCode::SEE_OTHER);

    let priv_res_id: i64 =
        sqlx::query_scalar("SELECT id FROM plg_downloads_resources WHERE category_id = $1")
            .bind(priv_cat.id)
            .fetch_one(&pool)
            .await
            .expect("priv res id");
    let priv_ver = DownloadsRepo::list_versions(&pool, priv_res_id)
        .await
        .expect("ver")[0]
        .id;

    // Guest cannot see it in directory or download it
    let guest_idx = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/downloads")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    let guest_idx_html = body_str(guest_idx).await;
    assert!(guest_idx_html.contains("OpenThermostat FW"));
    assert!(
        !guest_idx_html.contains("Secret Beta Build"),
        "restricted category resources must never leak to guests"
    );

    let guest_priv_dl = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/plugins/downloads/{priv_res_id}/versions/{priv_ver}/download"
                ))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(guest_priv_dl.status(), StatusCode::NOT_FOUND);

    // Authenticated member CAN download it
    let member_priv_dl = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/plugins/downloads/{priv_res_id}/versions/{priv_ver}/download"
                ))
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(member_priv_dl.status(), StatusCode::OK);
}
