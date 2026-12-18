use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GUEST_GROUP_ID, GroupId, PasswordScheme,
    REGISTERED_GROUP_ID,
};
use bw_core::webauthn::{COSE_ALG_ES256, b64url_decode, b64url_encode};
use bw_db::admin::AdminRepo;
use bw_db::forum::{CreateReplyInput, CreateTopicInput, ForumRepo};
use bw_db::users::{NewUserInput, UserRepo};
use bw_web::auth_middleware::sha256_bytes;
use bw_web::config::AppConfig;
use bw_web::router::build_router;
use bw_web::state::AppState;
use ciborium::Value as CborValue;
use http_body_util::BodyExt as _;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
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
    primary_group_id: GroupId,
) -> (bw_db::users::UserRecord, String, String) {
    let pw = Zeroizing::new("beyond-v11-pass-123".to_string());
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
            primary_group_id,
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("user");
    let raw_tok = format!("tok-v11-{username}");
    let csrf_secret = [41_u8; 32];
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
async fn threadmarks_reader_mode_in_thread_search_solutions_and_rbac_backlinks(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "Tech", "tech", 1)
        .await
        .expect("cat");
    let pub_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Homelab Help",
        "homelab-help",
        "Q&A",
        1,
        true,
    )
    .await
    .expect("pub_board");

    // Create a restricted staff-only board to verify backlink RBAC isolation.
    let priv_prof = AdminRepo::create_permission_profile(&pool, "Staff Private")
        .await
        .expect("prof");
    AdminRepo::set_board_permission(&pool, priv_prof.id, GUEST_GROUP_ID, "board.view", "deny")
        .await
        .expect("deny guest");
    AdminRepo::set_board_permission(
        &pool,
        priv_prof.id,
        REGISTERED_GROUP_ID,
        "board.view",
        "deny",
    )
    .await
    .expect("deny member");
    let priv_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        priv_prof.id,
        "Staff Room",
        "staff-room",
        "Hidden",
        2,
        true,
    )
    .await
    .expect("priv_board");

    let (alice, alice_cookie, alice_csrf) =
        seed_user(&pool, "alice_v11", REGISTERED_GROUP_ID).await;
    let (bob, bob_cookie, bob_csrf) = seed_user(&pool, "bob_v11", REGISTERED_GROUP_ID).await;
    let (admin, admin_cookie, admin_csrf) = seed_user(&pool, "admin_v11", GroupId(1)).await;

    let (topic, p1) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: alice.user_id(),
            author_name_snapshot: "alice_v11".to_string(),
            title: "ZFS Pool Build Log".to_string(),
            slug: "zfs-pool-build-log".to_string(),
            body_raw: "Initial hardware list with nvme drives.".to_string(),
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
            topic_id: bw_core::types::TopicId(topic.id),
            author_id: bob.user_id(),
            author_name_snapshot: "bob_v11".to_string(),
            subject: "Re: ZFS Pool Build Log".to_string(),
            body_raw: "Try setting ashift=12 for optimal alignment.".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("reply");

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 1. Bob (not OP, not mod) cannot create a threadmark -> 403
    let forbidden_tm = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/topics/{}/threadmarks", topic.id))
                .header(header::COOKIE, bob_cookie.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={bob_csrf}&post_id={}&label=Hijack",
                    p1.id
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(forbidden_tm.status(), StatusCode::FORBIDDEN);

    // 2. Alice (OP) creates a threadmark on Post #1 -> 303 redirect
    let ok_tm = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/topics/{}/threadmarks", topic.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={alice_csrf}&post_id={}&label=Hardware+BOM",
                    p1.id
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(ok_tm.status(), StatusCode::SEE_OTHER);

    // 3. Reader Mode (?reader=1) shows only Post #1 (threadmarked) and omits Post #2
    let reader_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-zfs-pool-build-log?reader=1", topic.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(reader_res.status(), StatusCode::OK);
    let reader_html = body_text(reader_res).await;
    assert!(reader_html.contains("Hardware BOM"));
    assert!(reader_html.contains("nvme drives"));
    assert!(!reader_html.contains("ashift=12"));

    // 4. In-Thread Search (?q=ashift) finds only Post #2
    let search_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-zfs-pool-build-log?q=ashift", topic.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(search_res.status(), StatusCode::OK);
    let search_html = body_text(search_res).await;
    assert!(search_html.contains("ashift=12"));
    assert!(!search_html.contains("nvme drives"));

    // 5. Enable Accepted Solutions on pub_board, then Alice marks Post #2 as Solution
    let enable_sol = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/admin/boards/{}/solutions", pub_board.id))
                .header(header::COOKIE, admin_cookie.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={admin_csrf}&enable_solutions=1")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(enable_sol.status(), StatusCode::SEE_OTHER);

    let mark_sol = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/topics/{}/solution", topic.id))
                .header(header::COOKIE, alice_cookie.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={alice_csrf}&post_id={}", p2.id)))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(mark_sol.status(), StatusCode::SEE_OTHER);

    let solved_board = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/boards/{}-homelab-help?filter=solved",
                    pub_board.id
                ))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(solved_board.status(), StatusCode::OK);
    let solved_html = body_text(solved_board).await;
    assert!(solved_html.contains("ZFS Pool Build Log"));
    assert!(solved_html.contains("Solved"));

    // 6. RBAC-filtered Internal Backlinks: create one public referencing topic & one staff-private referencing topic
    let ref_pub_body = format!(
        "See the build guide at /topics/{}-zfs-pool-build-log",
        topic.id
    );
    let (pub_ref_t, pub_ref_p) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: bob.user_id(),
            author_name_snapshot: "bob_v11".to_string(),
            title: "Public Backup Guide".to_string(),
            slug: "public-backup-guide".to_string(),
            body_raw: ref_pub_body.clone(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("pub ref");
    bw_db::beyond::BacklinkRepo::sync_for_post(
        &pool,
        bw_core::types::PostId(pub_ref_p.id),
        bw_core::types::TopicId(pub_ref_t.id),
        &ref_pub_body,
    )
    .await
    .expect("sync pub backlink");

    let (priv_ref_t, priv_ref_p) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(priv_board.id),
            prefix_id: None,
            author_id: admin.user_id(),
            author_name_snapshot: "admin_v11".to_string(),
            title: "Secret Staff Investigation".to_string(),
            slug: "secret-staff-investigation".to_string(),
            body_raw: ref_pub_body.clone(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("priv ref");
    bw_db::beyond::BacklinkRepo::sync_for_post(
        &pool,
        bw_core::types::PostId(priv_ref_p.id),
        bw_core::types::TopicId(priv_ref_t.id),
        &ref_pub_body,
    )
    .await
    .expect("sync priv backlink");

    // Guest sees ONLY Public Backup Guide in backlinks, NEVER Secret Staff Investigation!
    let topic_res = app
        .oneshot(
            Request::builder()
                .uri(format!("/topics/{}-zfs-pool-build-log", topic.id))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(topic_res.status(), StatusCode::OK);
    let topic_html = body_text(topic_res).await;
    assert!(topic_html.contains("Public Backup Guide"));
    assert!(!topic_html.contains("Secret Staff Investigation"));
    assert!(topic_html.contains("Accepted Solution"));
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn slow_mode_rate_limits_member_but_exempts_staff_and_exif_stripped_on_upload(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let cat = ForumRepo::create_category(&pool, "General", "general", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Debate",
        "debate",
        "",
        1,
        true,
    )
    .await
    .expect("board");

    let (member, member_cookie, member_csrf) =
        seed_user(&pool, "member_slow", REGISTERED_GROUP_ID).await;
    let (_admin, admin_cookie, admin_csrf) = seed_user(&pool, "admin_slow", GroupId(1)).await;

    let (topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: member.user_id(),
            author_name_snapshot: "member_slow".to_string(),
            title: "Heated Topic".to_string(),
            slug: "heated-topic".to_string(),
            body_raw: "Opening post".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // Admin enables 120s slow mode on topic
    let set_sm = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/topics/{}/slow-mode", topic.id))
                .header(header::COOKIE, admin_cookie.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&slow_mode_seconds=120"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(set_sm.status(), StatusCode::SEE_OTHER);

    // Member just created the opening post -> immediate reply is blocked with 429 Too Many Requests
    let blocked = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/topics/{}/reply", topic.id))
                .header(header::COOKIE, member_cookie.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={member_csrf}&body_raw=Too+fast+reply"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);

    // Admin bypasses slow mode cleanly
    let admin_r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri(format!("/topics/{}/reply", topic.id))
                .header(header::COOKIE, admin_cookie.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={admin_csrf}&body_raw=Mod+note+1"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(admin_r1.status(), StatusCode::SEE_OTHER);

    // Upload JPEG containing EXIF GPS secret via /composer/attachments -> stored file must strip EXIF!
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x07];
    jpeg.extend_from_slice(b"JFIF\0");
    let exif = b"Exif\0\0GPS_PRIVATE_HOME";
    jpeg.extend_from_slice(&[0xFF, 0xE1]);
    jpeg.extend_from_slice(&u16::try_from(exif.len() + 2).expect("u16").to_be_bytes());
    jpeg.extend_from_slice(exif);
    jpeg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x04, 0x11, 0x22, 0xFF, 0xD9]);

    let boundary = "----bwexiftestboundary";
    let mut mp = Vec::new();
    mp.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"photo.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n"
        )
        .as_bytes(),
    );
    mp.extend_from_slice(&jpeg);
    mp.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let up_res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/composer/attachments")
                .header(header::COOKIE, admin_cookie.as_str())
                .header("x-csrf-token", admin_csrf.as_str())
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(mp))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(up_res.status(), StatusCode::CREATED);
    let up_json: serde_json::Value = serde_json::from_str(&body_text(up_res).await).expect("json");
    let att_id = up_json["id"].as_i64().expect("att id");
    let storage_key: String =
        sqlx::query_scalar("SELECT storage_key FROM attachments WHERE id = $1")
            .bind(att_id)
            .fetch_one(&pool)
            .await
            .expect("storage_key");
    let stored_bytes = std::fs::read(tmp.path().join(&storage_key)).expect("read stored blob");
    assert!(!stored_bytes.windows(16).any(|w| w == b"GPS_PRIVATE_HOME"));
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn webauthn_passkey_registration_and_passwordless_login_end_to_end(pool: PgPool) {
    let tmp = TempDir::new().expect("tmp");
    let (user, user_cookie, user_csrf) = seed_user(&pool, "pk_alice", REGISTERED_GROUP_ID).await;

    let state = AppState::build(make_cfg(tmp.path().to_path_buf()), pool.clone(), None, true)
        .expect("state");
    let app = build_router(state);

    // 1. Start registration
    let start_reg = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/auth/passkeys/register/start")
                .header(header::COOKIE, user_cookie.as_str())
                .header("x-csrf-token", user_csrf.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(start_reg.status(), StatusCode::OK);
    let reg_opts: serde_json::Value =
        serde_json::from_str(&body_text(start_reg).await).expect("reg opts");
    let reg_ch_b64 = reg_opts["challenge"].as_str().expect("challenge");

    // Generate synthetic P-256 authenticator keypair
    let rng = SystemRandom::new();
    let pkcs8 =
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).expect("keygen");
    let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
        .expect("kp");
    let pub_bytes = kp.public_key().as_ref();

    let cose_key = CborValue::Map(vec![
        (CborValue::Integer(1.into()), CborValue::Integer(2.into())),
        (
            CborValue::Integer(3.into()),
            CborValue::Integer(i64::from(COSE_ALG_ES256).into()),
        ),
        (
            CborValue::Integer((-1).into()),
            CborValue::Integer(1.into()),
        ),
        (
            CborValue::Integer((-2).into()),
            CborValue::Bytes(pub_bytes[1..33].to_vec()),
        ),
        (
            CborValue::Integer((-3).into()),
            CborValue::Bytes(pub_bytes[33..65].to_vec()),
        ),
    ]);
    let mut cose_bytes = Vec::new();
    ciborium::into_writer(&cose_key, &mut cose_bytes).expect("cose");

    let rp_id = "community.example.com";
    let origin = "https://community.example.com";
    let cred_id = b"e2e-passkey-cred-1";
    let mut reg_ad = Vec::new();
    reg_ad.extend_from_slice(&Sha256::digest(rp_id.as_bytes()));
    reg_ad.push(0x41);
    reg_ad.extend_from_slice(&1_u32.to_be_bytes());
    reg_ad.extend_from_slice(&[0u8; 16]);
    reg_ad.extend_from_slice(&u16::try_from(cred_id.len()).expect("u16").to_be_bytes());
    reg_ad.extend_from_slice(cred_id);
    reg_ad.extend_from_slice(&cose_bytes);

    let att = CborValue::Map(vec![
        (
            CborValue::Text("fmt".to_string()),
            CborValue::Text("none".to_string()),
        ),
        (
            CborValue::Text("authData".to_string()),
            CborValue::Bytes(reg_ad),
        ),
    ]);
    let mut att_bytes = Vec::new();
    ciborium::into_writer(&att, &mut att_bytes).expect("att");

    let reg_cd = serde_json::json!({
        "type": "webauthn.create",
        "challenge": reg_ch_b64,
        "origin": origin,
    })
    .to_string();

    // 2. Finish registration
    let fin_reg = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/auth/passkeys/register/finish")
                .header(header::COOKIE, user_cookie.as_str())
                .header("x-csrf-token", user_csrf.as_str())
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "challenge": reg_ch_b64,
                        "client_data_json": b64url_encode(reg_cd.as_bytes()),
                        "attestation_object": b64url_encode(&att_bytes),
                        "label": "Hardware Key",
                    })
                    .to_string(),
                ))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(fin_reg.status(), StatusCode::OK);

    // 3. Start passwordless login
    let start_login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/auth/passkeys/login/start")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "username": user.username }).to_string(),
                ))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(start_login.status(), StatusCode::OK);
    let login_opts: serde_json::Value =
        serde_json::from_str(&body_text(start_login).await).expect("login opts");
    let login_ch_b64 = login_opts["challenge"].as_str().expect("login challenge");
    assert!(b64url_decode(login_ch_b64).is_ok());

    let login_cd = serde_json::json!({
        "type": "webauthn.get",
        "challenge": login_ch_b64,
        "origin": origin,
    })
    .to_string();
    let mut login_ad = Vec::new();
    login_ad.extend_from_slice(&Sha256::digest(rp_id.as_bytes()));
    login_ad.push(0x01);
    login_ad.extend_from_slice(&2_u32.to_be_bytes());
    let mut signed = login_ad.clone();
    signed.extend_from_slice(&Sha256::digest(login_cd.as_bytes()));
    let sig = kp.sign(&rng, &signed).expect("sign");

    // 4. Finish passwordless login -> 200 OK with Set-Cookie session
    let fin_login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .header(header::ORIGIN, "https://community.example.com")
                .uri("/auth/passkeys/login/finish")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "challenge": login_ch_b64,
                        "credential_id": b64url_encode(cred_id),
                        "client_data_json": b64url_encode(login_cd.as_bytes()),
                        "authenticator_data": b64url_encode(&login_ad),
                        "signature": b64url_encode(sig.as_ref()),
                    })
                    .to_string(),
                ))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(fin_login.status(), StatusCode::OK);
    assert_eq!(
        fin_login
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    let set_cookie = fin_login
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(set_cookie.contains("__Host-bw_session="));
    let session_pair = set_cookie
        .split(';')
        .next()
        .expect("cookie pair")
        .trim()
        .to_string();

    // Regression: passkey login MUST grant a normal authenticated session (not 2FA-enrollment-only!).
    let home_after_passkey = app
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, session_pair.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(home_after_passkey.status(), StatusCode::OK);
}
