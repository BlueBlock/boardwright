//! Optional Plugin Ecosystem — Phase 3 Integration & Regression Tests
//! (`PLG-005` Site-Wide Photo/Media Gallery & Member Albums + strict EXIF/GPS stripping + RBAC).

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GUEST_GROUP_ID, GroupId, PasswordScheme,
    PostId, REGISTERED_GROUP_ID,
};
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::media::{MediaRepo, NewAttachmentInput};
use bw_db::pool::run_plugin_migrations;
use bw_db::settings::SettingsRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_plugins::gallery::GalleryRepo;
use bw_web::auth_middleware::sha256_bytes;
use bw_web::config::AppConfig;
use bw_web::router::build_router;
use bw_web::state::AppState;
use sha2::{Digest as _, Sha256};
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
        &Zeroizing::new("PluginP3Pass123!".to_string()),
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
    let raw_tok = format!("tok-plg3-{username}");
    let csrf_secret = [99_u8; 32];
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

fn synthetic_jpeg_with_gps() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0xFF, 0xD8]); // SOI
    let exif = b"Exif\0\0GPS_LAT_40.7128N_74.0060W";
    let len = u16::try_from(exif.len() + 2).expect("len");
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(exif);
    out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x04, 0x01, 0x02, 0xFF, 0xD9]);
    out
}

fn build_multipart_upload(
    boundary: &str,
    csrf: &str,
    caption: &str,
    tags: &str,
    filename: &str,
    mime: &str,
    data: &[u8],
) -> Vec<u8> {
    let mut buf = Vec::new();
    for (k, v) in [("_csrf", csrf), ("caption", caption), ("tags", tags)] {
        buf.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        buf.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").as_bytes(),
        );
    }
    buf.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    buf.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"image\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    buf.extend_from_slice(data);
    buf.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    buf
}

#[sqlx::test(migrations = "../bw-db/migrations")]
async fn plg_005_gallery_rbac_thread_aggregation_albums_and_exif_gps_stripping(pool: PgPool) {
    let (state, app, _tmp) = setup_env(&pool).await;
    let (admin, admin_cookie, _admin_csrf) = seed_user(&pool, "galadmin", GroupId(1)).await;
    let (owner, owner_cookie, owner_csrf) = seed_user(&pool, "photog1", REGISTERED_GROUP_ID).await;
    let (_other, other_cookie, other_csrf) = seed_user(&pool, "viewer2", REGISTERED_GROUP_ID).await;

    // Create a public board + restricted board
    let cat = ForumRepo::create_category(&pool, "Photos", "photos", 1)
        .await
        .expect("cat");
    let pub_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Public Showcase",
        "public-showcase",
        "Open photo showcase",
        1,
        true,
    )
    .await
    .expect("pub board");

    let restricted_profile_id: i64 = sqlx::query_scalar(
        "INSERT INTO permission_profiles (name) VALUES ('gallery_restricted') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("profile");
    sqlx::query(
        "INSERT INTO board_permissions (profile_id, group_id, permission_key, effect)
         VALUES ($1, $2, 'board.view', 'deny'), ($1, $3, 'board.view', 'allow')
         ON CONFLICT (profile_id, group_id, permission_key) DO UPDATE SET effect = EXCLUDED.effect",
    )
    .bind(restricted_profile_id)
    .bind(GUEST_GROUP_ID.0)
    .bind(REGISTERED_GROUP_ID.0)
    .execute(&pool)
    .await
    .expect("perms");

    let priv_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        restricted_profile_id,
        "Members Only Photos",
        "members-only-photos",
        "Restricted",
        2,
        true,
    )
    .await
    .expect("priv board");

    // Seed one image attachment in public board and one in restricted board
    let (_t_pub, p_pub) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: owner.user_id(),
            author_name_snapshot: owner.display_name.clone(),
            title: "Public Sunset Shot".to_string(),
            slug: "public-sunset-shot".to_string(),
            body_raw: "Check out this sunset".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("t_pub");
    let (_t_priv, p_priv) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(priv_board.id),
            prefix_id: None,
            author_id: owner.user_id(),
            author_name_snapshot: owner.display_name.clone(),
            title: "Secret Club Meetup".to_string(),
            slug: "secret-club-meetup".to_string(),
            body_raw: "Private photo".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("t_priv");

    let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
    let sha = Sha256::digest(png_bytes).to_vec();
    for (post_id, fname) in [(p_pub.id, "sunset.png"), (p_priv.id, "secret_meetup.png")] {
        let att = MediaRepo::create_draft_attachment(
            &pool,
            NewAttachmentInput {
                uploader_id: owner.user_id(),
                filename: fname.to_string(),
                mime_type: "image/png".to_string(),
                size_bytes: i64::try_from(png_bytes.len()).expect("len"),
                sha256: sha.clone(),
                storage_key: format!("tmp/{fname}"),
                width: Some(100),
                height: Some(100),
                is_inline: true,
                is_avatar: false,
            },
        )
        .await
        .expect("att");
        MediaRepo::attach_drafts_to_post(
            &pool,
            PostId(post_id),
            owner.user_id(),
            &[bw_core::types::AttachmentId(att.id)],
        )
        .await
        .expect("bind");
    }

    // Disabled by default -> /plugins/gallery returns 404
    assert!(!state.is_plugin_enabled("gallery").await);
    let dis_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/gallery")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(dis_res.status(), StatusCode::NOT_FOUND);

    // Enable gallery plugin
    SettingsRepo::set_raw(
        &pool,
        "plugin.gallery.enabled",
        serde_json::json!(true),
        Some(admin.user_id()),
    )
    .await
    .expect("enable");

    // Guest sees ONLY the public board thread attachment, NEVER the restricted board photo
    let guest_gal = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/gallery?tab=threads")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(guest_gal.status(), StatusCode::OK);
    let guest_gal_html = body_str(guest_gal).await;
    assert!(guest_gal_html.contains("Public Sunset Shot"));
    assert!(
        !guest_gal_html.contains("Secret Club Meetup"),
        "restricted board thread attachments must never leak to guests"
    );

    // Member sees BOTH public and members-only thread attachments
    let member_gal = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/gallery?tab=threads")
                .header(header::COOKIE, &other_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    let member_gal_html = body_str(member_gal).await;
    assert!(member_gal_html.contains("Public Sunset Shot"));
    assert!(member_gal_html.contains("Secret Club Meetup"));

    // Owner creates a public album and a private album
    let pub_album_form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_csrf", &owner_csrf)
        .append_pair("title", "Homelab Rack Build")
        .append_pair("description", "Cable management photos")
        .append_pair("visibility", "public")
        .finish();
    let cr1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/plugins/gallery/albums")
                .header(header::COOKIE, &owner_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(pub_album_form))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(cr1.status(), StatusCode::SEE_OTHER);

    let priv_album_form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("_csrf", &owner_csrf)
        .append_pair("title", "Personal Drafts")
        .append_pair("visibility", "private")
        .finish();
    let cr2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/plugins/gallery/albums")
                .header(header::COOKIE, &owner_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(priv_album_form))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(cr2.status(), StatusCode::SEE_OTHER);

    let albums = GalleryRepo::list_visible_albums(&pool, Some(owner.id), false, None, 10, 0)
        .await
        .expect("albums");
    let pub_album = albums
        .iter()
        .find(|a| a.title == "Homelab Rack Build")
        .expect("pub album");
    let priv_album = albums
        .iter()
        .find(|a| a.title == "Personal Drafts")
        .expect("priv album");

    // Upload JPEG with GPS EXIF payload into public album
    let boundary = "----BwGalBoundary9876";
    let gps_jpg = synthetic_jpeg_with_gps();
    let up_body = build_multipart_upload(
        boundary,
        &owner_csrf,
        "Front rack view",
        "homelab, wiring",
        "rack.jpg",
        "image/jpeg",
        &gps_jpg,
    );
    let up_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/plugins/gallery/albums/{}/upload", pub_album.id))
                .header(header::COOKIE, &owner_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(up_body))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(up_res.status(), StatusCode::SEE_OTHER);

    // Reject disguised SVG upload with 400 Bad Request
    let svg_body = build_multipart_upload(
        boundary,
        &owner_csrf,
        "Bad svg",
        "",
        "evil.jpg",
        "image/jpeg",
        b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>",
    );
    let svg_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/plugins/gallery/albums/{}/upload", pub_album.id))
                .header(header::COOKIE, &owner_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(svg_body))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(svg_res.status(), StatusCode::BAD_REQUEST);

    // Verify served album image has ZERO EXIF/GPS bytes!
    let items = GalleryRepo::list_album_items(&pool, pub_album.id)
        .await
        .expect("items");
    assert_eq!(items.len(), 1);
    assert!(items[0].exif_stripped);

    let img_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/plugins/gallery/items/{}/image", items[0].id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(img_res.status(), StatusCode::OK);
    let img_bytes = to_bytes(img_res.into_body(), 1024 * 1024)
        .await
        .expect("bytes");
    assert!(
        !img_bytes.windows(7).any(|w| w == b"GPS_LAT"),
        "EXIF/GPS coordinates must be stripped automatically on upload"
    );

    // Tag filter returns matching album photo
    let tag_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/gallery?tag=homelab")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    let tag_html = body_str(tag_res).await;
    assert!(tag_html.contains("Front rack view"));

    // Visibility enforcement: unrelated member gets 404 on private album, owner & admin get 200
    let other_priv = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/plugins/gallery/albums/{}", priv_album.id))
                .header(header::COOKIE, &other_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(other_priv.status(), StatusCode::NOT_FOUND);

    let admin_priv = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/plugins/gallery/albums/{}", priv_album.id))
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(admin_priv.status(), StatusCode::OK);

    // Non-owner cannot delete someone else's album (403)
    let bad_del = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/plugins/gallery/albums/{}/delete", pub_album.id))
                .header(header::COOKIE, &other_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={other_csrf}")))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(bad_del.status(), StatusCode::FORBIDDEN);

    // Private Forum Mode blocks guest access to /plugins/gallery
    state.allow_guest_access.store(false, Ordering::Relaxed);
    let guest_priv = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/plugins/gallery")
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
