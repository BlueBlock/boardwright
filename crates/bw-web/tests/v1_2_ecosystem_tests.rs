use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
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
use bw_plugins::registry::build_signed_registry_index;
use bw_plugins::wasm::{
    generate_mldsa87_keypair, mldsa87_private_key_hex, mldsa87_public_key_hex,
    sign_manifest_mldsa87,
};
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
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn make_cfg(data_dir: PathBuf, plugins_dir: PathBuf) -> AppConfig {
    let mut cfg = AppConfig::default();
    cfg.site.public_url = "https://community.example.com".to_string();
    cfg.site.base_path = "/".to_string();
    cfg.storage.data_dir = data_dir;
    cfg.plugins.plugins_dir = plugins_dir;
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

async fn seed_admin(pool: &PgPool, username: &str) -> (bw_db::users::UserRecord, String, String) {
    let pw = Zeroizing::new("eco-v12-pass-123".to_string());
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
            primary_group_id: GroupId(1),
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("admin");
    let raw_tok = format!("tok-v12-{username}");
    let csrf_secret = [71_u8; 32];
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
async fn activitypub_federation_discovery_inbox_follow_and_strict_private_isolation(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "News", "news", 1)
        .await
        .expect("cat");
    let pub_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Public News",
        "public-news",
        "Announcements",
        1,
        true,
    )
    .await
    .expect("pub_board");

    let staff_prof = AdminRepo::create_permission_profile(&pool, "Staff Only AP")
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
        "Staff Secret",
        "staff-secret",
        "Hidden",
        2,
        true,
    )
    .await
    .expect("priv_board");

    let (admin, _, _) = seed_admin(&pool, "admin_ap").await;
    let (_pub_topic, pub_post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: admin.display_name.clone(),
            title: "Hello Fediverse".to_string(),
            slug: "hello-fediverse".to_string(),
            body_raw: "Welcome to Boardwright federation!".to_string(),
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
            title: "Classified".to_string(),
            slug: "classified".to_string(),
            body_raw: "TOP_SECRET_STAFF_CONTENT".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("priv_topic");

    let state = AppState::build(
        make_cfg(tmp.path().join("data"), tmp.path().join("plugins")),
        pool.clone(),
        None,
        true,
    )
    .expect("state");
    let app = build_router(state.clone());

    // 1. Disabled by default: WebFinger & Actor return 404
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/.well-known/webfinger?resource=acct:forum@community.example.com")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // 2. Enable federation
    SettingsRepo::set_raw(
        &pool,
        "federation.enabled",
        serde_json::json!(true),
        Some(admin.user_id()),
    )
    .await
    .expect("enable");

    // WebFinger resolves public board & site actor, but 404s private board!
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/.well-known/webfinger?resource=acct:public-news@community.example.com")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);
    let wf_body = body_text(res).await;
    assert!(wf_body.contains(&format!("/federation/boards/{}", pub_board.id)));

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/.well-known/webfinger?resource=acct:staff-secret@community.example.com")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // NodeInfo 2.1
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/federation/nodeinfo/2.1")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);
    let ni = body_text(res).await;
    assert!(ni.contains("\"boardwright\"") && ni.contains("\"activitypub\""));

    // Public board Group actor includes P-256 PEM + FIPS 204 ML-DSA-87 PQ assertionMethod
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/federation/boards/{}", pub_board.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);
    let actor_body = body_text(res).await;
    assert!(actor_body.contains("BEGIN PUBLIC KEY"));
    assert!(actor_body.contains("Fips204MlDsa87VerificationKey"));

    // Private board actor, outbox, and post object strictly 404
    for uri in [
        format!("/federation/boards/{}", priv_board.id),
        format!("/federation/boards/{}/outbox", priv_board.id),
        format!("/federation/posts/{}", priv_post.id),
    ] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&uri)
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(
            res.status(),
            StatusCode::NOT_FOUND,
            "private uri {uri} leaked!"
        );
    }

    // Public outbox & post object return Note with public content
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/federation/boards/{}/outbox", pub_board.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);
    let outbox = body_text(res).await;
    assert!(outbox.contains("Welcome to Boardwright federation!"));
    assert!(!outbox.contains("TOP_SECRET_STAFF_CONTENT"));

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/federation/posts/{}", pub_post.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);

    // 3. Inbox Digest + Signature enforcement & Follow / Undo flow
    let follow_json = serde_json::json!({
        "@context": "https://www.w3.org/ns/activitystreams",
        "id": "https://remote.example.net/follows/1",
        "type": "Follow",
        "actor": "https://remote.example.net/users/alice",
        "inbox": "https://remote.example.net/users/alice/inbox",
        "object": format!("https://community.example.com/federation/boards/{}", pub_board.id),
    })
    .to_string();

    // Missing Digest/Signature -> 401
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/federation/boards/{}/inbox", pub_board.id))
                .body(Body::from(follow_json.clone()))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // Valid SHA-256 Digest + Signature -> 202 Accepted, follower recorded, Accept job enqueued
    let digest = format!(
        "SHA-256={}",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(follow_json.as_bytes()))
    );
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/federation/boards/{}/inbox", pub_board.id))
                .header("digest", &digest)
                .header(
                    "signature",
                    "keyId=\"https://remote.example.net/users/alice#main-key\",signature=\"abc\"",
                )
                .body(Body::from(follow_json.clone()))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::ACCEPTED);

    let fol_body = body_text(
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
    assert!(fol_body.contains("\"totalItems\":1"));

    let job = JobsRepo::claim_next(&pool, "ap-test-worker")
        .await
        .expect("claim")
        .expect("accept job enqueued");
    assert_eq!(job.kind, "ap.deliver");

    // Undo(Follow) removes follower
    let undo_json = serde_json::json!({
        "@context": "https://www.w3.org/ns/activitystreams",
        "id": "https://remote.example.net/undo/1",
        "type": "Undo",
        "actor": "https://remote.example.net/users/alice",
        "object": { "type": "Follow" }
    })
    .to_string();
    let undo_digest = format!(
        "SHA-256={}",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(undo_json.as_bytes()))
    );
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/federation/boards/{}/inbox", pub_board.id))
                .header("digest", &undo_digest)
                .header(
                    "signature",
                    "keyId=\"https://remote.example.net/users/alice#main-key\",signature=\"abc\"",
                )
                .body(Body::from(undo_json))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::ACCEPTED);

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
    assert!(fol_after.contains("\"totalItems\":0"));

    // 4. Private Forum Mode hard gate blocks all federation discovery even while federation.enabled=true
    state.allow_guest_access.store(false, Ordering::Relaxed);
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/.well-known/webfinger?resource=acct:forum@community.example.com")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_ne!(res.status(), StatusCode::OK);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn admin_community_registry_pq_verify_and_install_end_to_end(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let bwp_dir = tmp.path().join("registry_files");
    let plugins_dir = tmp.path().join("plugins");
    std::fs::create_dir_all(&bwp_dir).expect("mkdir");

    let (ml_pk, ml_sk) = generate_mldsa87_keypair().expect("keygen");
    let ml_pk_spec = mldsa87_public_key_hex(&ml_pk);
    let ml_sk_hex = mldsa87_private_key_hex(&ml_sk);

    // Build a valid ML-DSA-87 signed .bwp bundle
    let manifest_toml = r#"
id = "hello_center"
name = "Hello Center"
version = "1.2.0"
author = "Boardwright Ecosystem"
description = "Signed community center plugin"
api_compat = "1"
capabilities = ["ui.slot"]
"#;
    // Minimal valid WASM binary header (magic + version 1)
    let wasm_bytes: [u8; 8] = [0x00, b'a', b's', b'm', 0x01, 0x00, 0x00, 0x00];
    let manifest_sha256 = format!(
        "{}  plugin.toml\n{}  plugin.wasm\n",
        hex::encode(Sha256::digest(manifest_toml.as_bytes())),
        hex::encode(Sha256::digest(wasm_bytes)),
    );
    let sig_hex = sign_manifest_mldsa87(&ml_sk, &manifest_sha256).expect("sign bwp");

    let mut zbuf = std::io::Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut zbuf);
        let opts = SimpleFileOptions::default();
        zw.start_file("plugin.toml", opts).expect("f1");
        zw.write_all(manifest_toml.as_bytes()).expect("w1");
        zw.start_file("plugin.wasm", opts).expect("f2");
        zw.write_all(&wasm_bytes).expect("w2");
        zw.start_file("MANIFEST.sha256", opts).expect("fm");
        zw.write_all(manifest_sha256.as_bytes()).expect("wm");
        zw.start_file("SIGNATURE.mldsa87", opts).expect("fs");
        zw.write_all(sig_hex.as_bytes()).expect("ws");
        zw.finish().expect("fin");
    }
    std::fs::write(bwp_dir.join("hello_center.bwp"), zbuf.into_inner()).expect("write bwp");

    // Build PQ-signed static registry index.json
    let envelope = build_signed_registry_index(
        &bwp_dir,
        "",
        "Boardwright Community Center",
        Some(&ml_sk_hex),
        None,
    )
    .expect("build registry");
    let index_path = bwp_dir.join("index.json");
    let index_json = serde_json::to_string_pretty(&envelope).expect("json");
    std::fs::write(&index_path, &index_json).expect("write index");

    let file_url = format!(
        "file:///{}",
        index_path.to_string_lossy().replace('\\', "/")
    );

    let (_admin, admin_cookie, admin_csrf) = seed_admin(&pool, "admin_reg").await;
    let state = AppState::build(
        make_cfg(tmp.path().join("data"), plugins_dir.clone()),
        pool.clone(),
        None,
        true,
    )
    .expect("state");
    let app = build_router(state);

    // 1. Admin configures Registry URL & pinned PQ public key
    let form_body = format!(
        "_csrf={admin_csrf}&registry_url={}&trusted_keys={}",
        url::form_urlencoded::byte_serialize(file_url.as_bytes()).collect::<String>(),
        url::form_urlencoded::byte_serialize(ml_pk_spec.as_bytes()).collect::<String>(),
    );
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/plugins/registry/config")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(form_body))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);

    // 2. /admin/plugins displays verified catalog entry
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin/plugins")
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::OK);
    let html = body_text(res).await;
    assert!(html.contains("Boardwright Community Center"));
    assert!(html.contains("Hello Center"));
    assert!(html.contains("Verified: ml-dsa-87"));

    // 3. One-click Verify & Install extracts verified bundle into plugins_dir
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/plugins/registry/install")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&plugin_id=hello_center"
                )))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert!(
        plugins_dir
            .join("hello_center")
            .join("plugin.wasm")
            .exists()
    );

    // 4. Tampered index.json is strictly rejected
    std::fs::write(&index_path, index_json.replace("Hello Center", "Tampered")).expect("tamper");
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/plugins/registry/install")
                .header(header::COOKIE, &admin_cookie)
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&plugin_id=hello_center"
                )))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}
