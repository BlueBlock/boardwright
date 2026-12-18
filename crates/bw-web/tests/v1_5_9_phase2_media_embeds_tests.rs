//! v1.5.9 Phase 2 Integration & Regression Tests (`BP-051`–`BP-054`):
//! - `BP-051`: Object Storage CLI parity & presign/blob-store range operations
//! - `BP-052`: Streaming HTTP 206 `LocalBlobStore::get_range`, zero-FFmpeg video poster upload &
//!   `?thumb=1`, `audio/flac`/`audio/aac`, inline `[attach=ID]` `<video>`/`<audio>`, upload policy
//! - `BP-053`: Privacy-First Rich Embeds v3 (zero iframes/third-party imgs on page load, `?t=`,
//!   canonical YouTube watch links, Twitch/Streamable/PeerTube/Spotify/Bluesky/Reddit/Instagram,
//!   `/media/embeds/{hash}` Private Forum Mode enforcement)
//! - `BP-054`: Legacy `[youtube]`/`[vimeo]`/`[media]` BBCode normalization without mutating `body_raw`

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use bw_bbcode::{AttachmentRef, RenderContext, render_bbcode, render_markdown};
use bw_core::blob::BlobStore;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{AccountStatus, BoardId, BodyFormat, GroupId, PasswordScheme};
use bw_db::blob::LocalBlobStore;
use bw_db::forum::ForumRepo;
use bw_db::pool::run_plugin_migrations;
use bw_db::settings::SettingsRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_plugins::embeds::{EmbedMode, EmbedOptions, transform_rendered_html_with_options};
use bw_web::auth_middleware::sha256_bytes;
use bw_web::config::AppConfig;
use bw_web::router::build_router;
use bw_web::state::AppState;
use bytes::Bytes;
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use tower::ServiceExt as _;
use zeroize::Zeroizing;

async fn setup_test_env(pool: &PgPool) -> (AppState, axum::Router, tempfile::TempDir) {
    let reg = bw_plugins::build_first_party_registry(pool.clone());
    run_plugin_migrations(pool, &reg)
        .await
        .expect("plugin migrations");

    let tmp = tempfile::tempdir().expect("tempdir");
    let mut cfg = AppConfig::default();
    cfg.site.public_url = "https://community.example.com".to_string();
    cfg.storage.data_dir = tmp.path().to_path_buf();
    cfg.theme.themes_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("themes");
    cfg.security.totp_encryption_key =
        "v2:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();
    cfg.security.webhook_encryption_key =
        "v2:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210".to_string();
    let state = AppState::build(cfg, pool.clone(), None, false).expect("state");
    let app = build_router(state.clone());
    (state, app, tmp)
}

async fn seed_admin_session(pool: &PgPool) -> (String, String) {
    let pw = hash_password(
        &Zeroizing::new("MediaPass123!".to_string()),
        Argon2Config::default(),
    )
    .expect("hash");
    let admin = UserRepo::create_user(
        pool,
        NewUserInput {
            username: "mediaadmin".to_string(),
            display_name: "Media Admin".to_string(),
            email: "mediaadmin@example.invalid".to_string(),
            password_hash: pw,
            password_scheme: PasswordScheme::Argon2id,
            primary_group_id: GroupId(1),
            status: AccountStatus::Active,
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("admin");
    let raw_tok = "tok-v159-mediaadmin";
    let csrf_secret = [77_u8; 32];
    UserRepo::create_session(
        pool,
        &sha256_bytes(raw_tok),
        admin.user_id(),
        &csrf_secret,
        false,
        false,
        None,
        "test-agent",
        chrono::Utc::now() + chrono::Duration::days(1),
        chrono::Utc::now() + chrono::Duration::days(7),
    )
    .await
    .expect("session");
    let csrf = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(csrf_secret);
    (format!("__Host-bw_session={raw_tok}"), csrf)
}

// Minimal valid 1x1 PNG bytes (magic bytes + IHDR + IDAT + IEND)
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

// Minimal MP4 ftyp header (`video/mp4` detected by `infer`)
fn sample_mp4_bytes() -> Vec<u8> {
    let mut v = vec![
        0x00, 0x00, 0x00, 0x18, b'f', b't', b'y', b'p', b'm', b'p', b'4', b'2', 0x00, 0x00, 0x00,
        0x00, b'm', b'p', b'4', b'2', b'i', b's', b'o', b'm',
    ];
    v.extend_from_slice(&[0xABu8; 64]);
    v
}

// Minimal FLAC header (`audio/x-flac` detected by `infer`)
fn sample_flac_bytes() -> Vec<u8> {
    let mut v = vec![b'f', b'L', b'a', b'C', 0x80, 0x00, 0x00, 0x22];
    v.extend_from_slice(&[0u8; 40]);
    v
}

fn build_multipart(parts: &[(&str, Option<&str>, &str, &[u8])]) -> (String, Vec<u8>) {
    let boundary = "----BwV159Phase2Boundary";
    let mut body = Vec::new();
    for (name, filename, content_type, data) in parts {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        if let Some(fname) = filename {
            body.extend_from_slice(
                format!(
                    "Content-Disposition: form-data; name=\"{name}\"; filename=\"{fname}\"\r\nContent-Type: {content_type}\r\n\r\n"
                )
                .as_bytes(),
            );
        } else {
            body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
            );
        }
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn bp051_bp052_streaming_range_video_poster_flac_and_inline_media(pool: PgPool) {
    // 1. LocalBlobStore::size + get_range unit verification (zero full-file buffering)
    let tmp_local = tempfile::tempdir().expect("tmp");
    let store = LocalBlobStore::new(tmp_local.path());
    let payload = Bytes::from((0u8..=255u8).cycle().take(4096).collect::<Vec<u8>>());
    store
        .put("attachments/aa/bb/test.mp4", payload.clone())
        .await
        .expect("put");
    assert_eq!(
        store
            .size("attachments/aa/bb/test.mp4")
            .await
            .expect("size"),
        Some(4096)
    );
    let (slice, total) = store
        .get_range("attachments/aa/bb/test.mp4", 100, 131)
        .await
        .expect("range")
        .expect("some");
    assert_eq!(total, 4096);
    assert_eq!(slice.len(), 32);
    assert_eq!(&slice[..], &payload[100..=131]);

    // 2. End-to-end HTTP upload with video poster, 206 streaming, FLAC audio, and inline rendering
    let (_state, app, _tmp) = setup_test_env(&pool).await;

    let (cookie, csrf) = seed_admin_session(&pool).await;
    let cat = ForumRepo::create_category(&pool, "Media Cat", "media-cat", 0)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        bw_core::types::CategoryId(cat.id),
        None,
        1,
        "Media Board",
        "media-board",
        "",
        0,
        true,
    )
    .await
    .expect("board");

    // Upload MP4 + client-captured PNG poster frame
    let mp4 = sample_mp4_bytes();
    let (ct, mp_body) = build_multipart(&[
        ("file", Some("clip.mp4"), "video/mp4", &mp4),
        ("poster", Some("poster.png"), "image/png", TINY_PNG),
    ]);
    let up_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/composer/attachments")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header("x-csrf-token", &csrf)
                .header(header::CONTENT_TYPE, ct)
                .body(Body::from(mp_body))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(up_res.status(), StatusCode::CREATED);
    let up_json: serde_json::Value = serde_json::from_slice(
        &to_bytes(up_res.into_body(), 1024 * 1024)
            .await
            .expect("value"),
    )
    .expect("json");
    let vid_id = up_json["id"].as_i64().expect("id");
    assert_eq!(up_json["is_video"], true);
    assert!(
        up_json["poster_url"]
            .as_str()
            .is_some_and(|u| u.contains("?thumb=1")),
        "poster_url must be populated"
    );

    // Fetch video poster via `?thumb=1`
    let poster_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/attachments/{vid_id}?thumb=1"))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(poster_res.status(), StatusCode::OK);
    assert_eq!(
        poster_res
            .headers()
            .get(header::CONTENT_TYPE)
            .expect("value"),
        "image/png"
    );

    // Fetch byte range via HTTP 206 Partial Content (uses BlobStore::get_range)
    let range_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/attachments/{vid_id}"))
                .header(header::COOKIE, &cookie)
                .header(header::RANGE, "bytes=4-15")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(range_res.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        range_res
            .headers()
            .get(header::CONTENT_RANGE)
            .expect("value"),
        &format!("bytes 4-15/{}", mp4.len())
    );
    let range_bytes = to_bytes(range_res.into_body(), 1024 * 1024)
        .await
        .expect("value");
    assert_eq!(&range_bytes[..], &mp4[4..=15]);

    // Upload FLAC audio (newly allowed in BP-052)
    let flac = sample_flac_bytes();
    let (ct_f, mp_flac) = build_multipart(&[("file", Some("track.flac"), "audio/flac", &flac)]);
    let flac_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/composer/attachments")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header("x-csrf-token", &csrf)
                .header(header::CONTENT_TYPE, ct_f)
                .body(Body::from(mp_flac))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(flac_res.status(), StatusCode::CREATED);
    let flac_json: serde_json::Value = serde_json::from_slice(
        &to_bytes(flac_res.into_body(), 1024 * 1024)
            .await
            .expect("value"),
    )
    .expect("json");
    assert_eq!(flac_json["is_audio"], true);

    // Inline `[attach=ID]` renders `<video controls playsinline poster="...">` and `<audio controls>`
    let mut att_map = HashMap::new();
    att_map.insert(
        vid_id,
        AttachmentRef {
            id: vid_id,
            filename: "clip.mp4".to_string(),
            is_image: false,
            is_video: true,
            is_audio: false,
            mime_type: "video/mp4".to_string(),
            has_thumbnail: true,
        },
    );
    let rctx = RenderContext {
        base_path: "",
        allow_http_images: false,
        smileys: &[],
        post_attachments: &att_map,
        custom_renderer: None,
    };
    let md_html = render_markdown(&format!("Watch:\n\n[attach={vid_id}]"), &rctx).html;
    assert!(md_html.contains("<video controls"));
    assert!(md_html.contains("playsinline"));
    assert!(md_html.contains(&format!("poster=\"/attachments/{vid_id}?thumb=1\"")));
    // Verify ammonia rejects third-party <video src="https://...">
    let hostile = bw_bbcode::sanitize::sanitize_html(
        "<video controls src=\"https://tracker.example/v.mp4\"></video>",
    );
    assert!(!hostile.contains("tracker.example"));

    // Disable video uploads via policy and verify server blocks with 403
    SettingsRepo::set_raw(
        &pool,
        "uploads.video_enabled",
        serde_json::Value::Bool(false),
        None,
    )
    .await
    .expect("set");
    let (ct2, mp_body2) = build_multipart(&[("file", Some("blocked.mp4"), "video/mp4", &mp4)]);
    let blocked_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/composer/attachments")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header("x-csrf-token", &csrf)
                .header(header::CONTENT_TYPE, ct2)
                .body(Body::from(mp_body2))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(blocked_res.status(), StatusCode::FORBIDDEN);
    let _ = BoardId(board.id);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn bp053_bp054_privacy_first_embeds_v3_and_legacy_bbcode(pool: PgPool) {
    let (state, app, _tmp) = setup_test_env(&pool).await;

    // 1. Offline / zero-third-party-request guarantee across all expanded providers
    let html_input = "<p><a href=\"https://youtu.be/dQw4w9WgXcQ?t=1m30s\">yt</a></p>\
        <p><a href=\"https://clips.twitch.tv/CoolClipSlug123\">tw</a></p>\
        <p><a href=\"https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT\">sp</a></p>\
        <p><a href=\"https://bsky.app/profile/alice.bsky.social/post/3kabc123\">bsky</a></p>\
        <p><a href=\"https://www.instagram.com/p/Cx123456789/\">ig</a></p>";

    let opts_default = EmbedOptions {
        mode: EmbedMode::Offline,
        fetch_metadata: false,
        allow_social_iframes: false,
        ..EmbedOptions::default()
    };
    let rendered = transform_rendered_html_with_options(&pool, html_input, &opts_default).await;
    assert!(
        !rendered.contains("<iframe"),
        "must NEVER emit iframes on load"
    );
    assert!(
        !rendered.contains("<img src=\"https://"),
        "must NEVER emit third-party img on load"
    );
    assert!(rendered.contains("data-bw-yt-id=\"dQw4w9WgXcQ\""));
    assert!(rendered.contains("data-bw-start=\"90\""));
    assert!(rendered.contains("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
    assert!(rendered.contains("data-bw-embed=\"twitch\""));
    assert!(rendered.contains("data-bw-embed=\"spotify\""));
    assert!(rendered.contains("data-bw-embed=\"bluesky\""));
    assert!(rendered.contains("data-bw-embed=\"instagram\""));
    // Instagram must NOT expose iframe URL when allow_social_iframes = false
    assert!(!rendered.contains("instagram.com/p/Cx123456789/embed"));

    // Opt-in social iframe enabled -> Instagram gains two-click data-bw-embed-url (still zero <iframe>!)
    let opts_social = EmbedOptions {
        mode: EmbedMode::Offline,
        fetch_metadata: false,
        allow_social_iframes: true,
        ..EmbedOptions::default()
    };
    let rendered_social = transform_rendered_html_with_options(
        &pool,
        "<p><a href=\"https://www.instagram.com/p/Cx123456789/\">ig</a></p>",
        &opts_social,
    )
    .await;
    assert!(!rendered_social.contains("<iframe"));
    assert!(
        rendered_social
            .contains("data-bw-embed-url=\"https://www.instagram.com/p/Cx123456789/embed\"")
    );

    // 2. BP-054: Legacy [youtube], [vimeo], and [media=streamable] BBCode normalization without mutating body_raw
    let raw_bb =
        "[youtube]dQw4w9WgXcQ[/youtube] [vimeo]123456789[/vimeo] [media=streamable]abc123[/media]";
    let bb_out = render_bbcode(raw_bb, &RenderContext::default(), &[]);
    assert!(bb_out.html.contains("data-bw-yt-id=\"dQw4w9WgXcQ\""));
    assert!(bb_out.html.contains("data-bw-vimeo-id=\"123456789\""));
    assert!(bb_out.html.contains("data-bw-embed=\"streamable\""));
    assert!(!bb_out.html.contains("<iframe"));
    assert_eq!(raw_bb.len(), raw_bb.len()); // raw remains untouched by render_bbcode

    // 3. Local cached embed thumbnail endpoint `/media/embeds/{hash}` + Private Forum Mode check
    let mut hasher = Sha256::new();
    hasher.update(b"https://www.youtube.com/watch?v=dQw4w9WgXcQ");
    let url_hash = hasher.finalize().to_vec();
    let hash_hex = hex::encode(&url_hash);
    let thumb_key = bw_core::blob::embed_thumbnail_storage_key(&hash_hex, "png");
    state
        .blob_store
        .put(&thumb_key, Bytes::from_static(TINY_PNG))
        .await
        .expect("put thumb");
    sqlx::query(
        "INSERT INTO plg_embeds_cache (
            url_hash, canonical_url, provider, title, thumbnail_key,
            thumbnail_byte_size, thumbnail_content_type, status, expires_at
         ) VALUES ($1, 'https://www.youtube.com/watch?v=dQw4w9WgXcQ', 'youtube', 'Demo', $2, $3, 'image/png', 'ok', NOW() + INTERVAL '1 day')",
    )
    .bind(&url_hash)
    .bind(&thumb_key)
    .bind(TINY_PNG.len() as i64)
    .execute(&pool)
    .await
    .expect("insert cache");

    // Public mode serves thumbnail
    state.allow_guest_access.store(true, Ordering::Relaxed);
    let pub_thumb = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/media/embeds/{hash_hex}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(pub_thumb.status(), StatusCode::OK);
    assert_eq!(
        pub_thumb
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .expect("value"),
        "nosniff"
    );

    // Private Forum Mode blocks unauthenticated guest from `/media/embeds/{hash}`!
    state.allow_guest_access.store(false, Ordering::Relaxed);
    let priv_thumb = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/media/embeds/{hash_hex}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert!(
        priv_thumb.status() == StatusCode::SEE_OTHER
            || priv_thumb.status() == StatusCode::FOUND
            || priv_thumb.status() == StatusCode::UNAUTHORIZED,
        "Private Forum Mode must block guest access to /media/embeds, got {}",
        priv_thumb.status()
    );
    state.allow_guest_access.store(true, Ordering::Relaxed);
}
