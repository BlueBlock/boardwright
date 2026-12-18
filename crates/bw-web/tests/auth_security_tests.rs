use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::totp::{decrypt_totp_secret, totp_code_at};
use bw_core::types::{AccountStatus, BodyFormat, GroupId, PasswordScheme, REGISTERED_GROUP_ID};
use bw_db::auth::AuthRepo;
use bw_db::settings::SettingsRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_web::auth_handlers::sign_form_timestamp;
use bw_web::auth_middleware::sha256_bytes;
use bw_web::client_ip::PeerIp;
use bw_web::config::AppConfig;
use bw_web::router::build_router;
use bw_web::state::AppState;
use http_body_util::BodyExt as _;
use sha1::{Digest as _, Sha1};
use sqlx::PgPool;
use tower::ServiceExt as _;
use zeroize::Zeroizing;

fn test_config() -> AppConfig {
    let mut cfg = AppConfig::default();
    cfg.site.public_url = "https://community.example.com".to_string();
    cfg.site.base_path = "/".to_string();
    cfg.theme.themes_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("themes");
    cfg.security.totp_encryption_key =
        "v1:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();
    cfg.security.webhook_encryption_key =
        "v1:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210".to_string();
    cfg.security.register_min_submit_seconds = 0;
    cfg
}

fn extract_set_cookie_pair(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    for hv in headers.get_all(header::SET_COOKIE) {
        let Ok(raw) = hv.to_str() else {
            continue;
        };
        if let Some(first) = raw.split(';').next() {
            let trimmed = first.trim();
            if trimmed.starts_with(&format!("{name}=")) {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn extract_hidden_input(html: &str, name: &str) -> Option<String> {
    let needle = format!("name=\"{name}\" value=\"");
    let start = html.find(&needle)? + needle.len();
    let end = html[start..].find('"')? + start;
    Some(html[start..end].to_string())
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn private_forum_guard_blocks_all_non_allowlisted_routes(pool: PgPool) {
    let state = AppState::build(test_config(), pool, None, false).expect("state");
    let app = build_router(state);

    // 1. Standard browser GET to `/` or `/admin` redirects `302` to `/login?next=...`
    for path in ["/", "/admin", "/settings/account/2fa-setup"] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("res");
        assert_eq!(res.status(), StatusCode::FOUND, "path {path}");
        let loc = res
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .expect("location");
        assert!(loc.starts_with("/login?next="), "location={loc}");
        assert_eq!(
            res.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("private, no-store")
        );
    }

    // 2. HTMX request returns `401` with `HX-Redirect: /login`
    let hx = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header("hx-request", "true")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(hx.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        hx.headers()
            .get("hx-redirect")
            .and_then(|v| v.to_str().ok()),
        Some("/login")
    );

    // 3. Allowlisted routes stay accessible without auth
    for path in [
        "/login",
        "/register",
        "/healthz",
        "/readyz",
        "/themes/default/assets/theme.css",
    ] {
        let ok = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("res");
        assert_eq!(ok.status(), StatusCode::OK, "allowlisted {path}");
    }
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn login_rehashes_legacy_smf_sha1_and_bcrypt_and_sets_hashed_session(pool: PgPool) {
    // User A with legacy SMF 2.0 SHA-1 hash: sha1(lowercase_utf8(username) + raw_password)
    let raw_pw = "legacy-secret-pass-99";
    let mut sha = Sha1::new();
    sha.update("legacysha1".as_bytes());
    sha.update(raw_pw.as_bytes());
    let sha1_hash = hex::encode(sha.finalize());

    let user_a = UserRepo::create_user(
        &pool,
        NewUserInput {
            username: "LegacySha1".to_string(),
            display_name: "Legacy Display".to_string(),
            email: "legacy-sha1@example.invalid".to_string(),
            password_hash: sha1_hash,
            password_scheme: PasswordScheme::SmfSha1,
            status: AccountStatus::Active,
            primary_group_id: REGISTERED_GROUP_ID,
            default_post_format: BodyFormat::SmfBbcode,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("user a");

    // User B with legacy SMF 2.1 bcrypt hash
    let bcrypt_hash = bcrypt::hash(raw_pw, 4).expect("bcrypt");
    let user_b = UserRepo::create_user(
        &pool,
        NewUserInput {
            username: "legacybcrypt".to_string(),
            display_name: "Bcrypt Display".to_string(),
            email: "legacy-bcrypt@example.invalid".to_string(),
            password_hash: bcrypt_hash,
            password_scheme: PasswordScheme::SmfBcrypt,
            status: AccountStatus::Active,
            primary_group_id: REGISTERED_GROUP_ID,
            default_post_format: BodyFormat::SmfBbcode,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("user b");

    let state = AppState::build(test_config(), pool.clone(), None, false).expect("state");
    let app = build_router(state);

    // Log in User A *using email address* — must still hash `username` (`legacysha1`), NOT email!
    let login_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "identifier=legacy-sha1%40example.invalid&password={raw_pw}&next=%2F"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(login_res.status(), StatusCode::SEE_OTHER);

    // Must set `__Host-bw_session` cookie (because base_path == "" and public_url is https://)
    let cookie_pair =
        extract_set_cookie_pair(login_res.headers(), "__Host-bw_session").expect("__Host cookie");
    let raw_token = cookie_pair
        .strip_prefix("__Host-bw_session=")
        .expect("prefix");

    // Database must store SHA-256(raw_token), NOT raw_token
    let active = UserRepo::get_active_session_by_hash(&pool, &sha256_bytes(raw_token))
        .await
        .expect("query")
        .expect("session exists");
    assert_eq!(active.user_id, user_a.id);

    // User A password scheme transparently upgraded to argon2id
    let upgraded_a = UserRepo::find_by_id(&pool, user_a.user_id())
        .await
        .expect("find")
        .expect("exists");
    assert_eq!(upgraded_a.password_scheme, "argon2id");
    assert!(upgraded_a.password_hash.starts_with("$argon2id$"));

    // User B bcrypt also upgrades cleanly to argon2id
    let res_b = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "identifier=legacybcrypt&password={raw_pw}"
                )))
                .expect("req"),
        )
        .await
        .expect("res b");
    assert_eq!(res_b.status(), StatusCode::SEE_OTHER);
    let upgraded_b = UserRepo::find_by_id(&pool, user_b.user_id())
        .await
        .expect("find b")
        .expect("exists");
    assert_eq!(upgraded_b.password_scheme, "argon2id");
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn csrf_rejects_missing_or_mismatched_token_and_origin(pool: PgPool) {
    let pw = Zeroizing::new("valid-passphrase-123".to_string());
    let hash = hash_password(&pw, Argon2Config::default()).expect("hash");
    let user = UserRepo::create_user(
        &pool,
        NewUserInput {
            username: "csrfuser".to_string(),
            display_name: "CSRF User".to_string(),
            email: "csrf@example.invalid".to_string(),
            password_hash: hash,
            password_scheme: PasswordScheme::Argon2id,
            status: AccountStatus::Active,
            primary_group_id: REGISTERED_GROUP_ID,
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("user");

    let state = AppState::build(test_config(), pool.clone(), None, false).expect("state");
    let app = build_router(state);

    let login_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "identifier=csrfuser&password=valid-passphrase-123",
                ))
                .expect("req"),
        )
        .await
        .expect("res");
    let cookie = extract_set_cookie_pair(login_res.headers(), "__Host-bw_session").expect("cookie");

    // Fetch home page to read `<meta name="csrf-token" content="...">`
    let home = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("home");
    assert_eq!(
        home.headers()
            .get(header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("same-origin")
    );
    let body = String::from_utf8(
        home.into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8");
    let marker = "<meta name=\"csrf-token\" content=\"";
    let start = body.find(marker).expect("csrf meta") + marker.len();
    let end = body[start..].find('"').expect("quote") + start;
    let csrf = &body[start..end];

    // 1. Missing Origin/Referer -> 403
    let no_origin = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/logout")
                .header(header::COOKIE, cookie.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={csrf}")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(no_origin.status(), StatusCode::FORBIDDEN);

    // 2. Wrong Origin -> 403
    let bad_origin = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/logout")
                .header(header::COOKIE, cookie.as_str())
                .header(header::ORIGIN, "https://attacker.example")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={csrf}")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);

    // 2b. `Origin: null` without `Sec-Fetch-Site: same-origin` -> 403
    let null_origin = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/logout")
                .header(header::COOKIE, cookie.as_str())
                .header(header::ORIGIN, "null")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={csrf}")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(null_origin.status(), StatusCode::FORBIDDEN);

    // 3. Valid Origin + wrong CSRF token -> 403
    let bad_tok = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/logout")
                .header(header::COOKIE, cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("_csrf=wrong-token"))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(bad_tok.status(), StatusCode::FORBIDDEN);

    // 4. Valid Origin + `X-CSRF-Token` header -> 303 + session revoked in DB!
    let good_logout = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/logout")
                .header(header::COOKIE, cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header("x-csrf-token", csrf)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(good_logout.status(), StatusCode::SEE_OTHER);

    // Reusing old cookie must now be rejected by PrivateForumGuard (`302 /login`)
    let after_logout = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(after_logout.status(), StatusCode::FOUND);
    let _ = user;
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn totp_2fa_enrollment_challenge_replay_guard_and_recovery_codes(pool: PgPool) {
    // Enable group-level `require_2fa` on Administrators (group 1)
    sqlx::query("UPDATE groups SET require_2fa = TRUE WHERE id = 1")
        .execute(&pool)
        .await
        .expect("require_2fa");

    let pw = Zeroizing::new("admin-strong-pass-42".to_string());
    let hash = hash_password(&pw, Argon2Config::default()).expect("hash");
    let admin = UserRepo::create_user(
        &pool,
        NewUserInput {
            username: "admin2fa".to_string(),
            display_name: "Admin 2FA".to_string(),
            email: "admin2fa@example.invalid".to_string(),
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

    let state = AppState::build(test_config(), pool.clone(), None, false).expect("state");
    let totp_key = state.totp_key;
    let app = build_router(state);

    // 1. Login without 2FA enrolled yet -> restricted enrollment session -> redirect to 2fa-setup
    let login1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "identifier=admin2fa&password=admin-strong-pass-42",
                ))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(login1.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        login1
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/settings/account/2fa-setup")
    );
    let enroll_cookie =
        extract_set_cookie_pair(login1.headers(), "__Host-bw_session").expect("cookie");

    // Trying to access `/admin` during enrollment-only session must redirect back to 2fa-setup
    let blocked_admin = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin")
                .header(header::COOKIE, enroll_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(blocked_admin.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        blocked_admin
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/settings/account/2fa-setup")
    );

    // 2. GET /settings/account/2fa-setup generates inline SVG QR & stores encrypted pending secret
    let setup_get = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings/account/2fa-setup")
                .header(header::COOKIE, enroll_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(setup_get.status(), StatusCode::OK);
    let setup_html = String::from_utf8(
        setup_get
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8");
    assert!(setup_html.contains("<svg"));
    let setup_csrf = extract_hidden_input(&setup_html, "_csrf").expect("csrf");

    let totp_row = AuthRepo::get_user_totp(&pool, admin.user_id())
        .await
        .expect("totp row")
        .expect("exists");
    let raw_secret = decrypt_totp_secret(&totp_key, admin.user_id(), &totp_row.secret_encrypted)
        .expect("decrypt");
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_secs();
    let cur_step = now_secs / 30;
    let cur_code = totp_code_at(&raw_secret, cur_step);

    // 3. POST /settings/account/2fa-setup activates 2FA, rotates session, and displays 10 recovery codes
    let setup_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/account/2fa-setup")
                .header(header::COOKIE, enroll_cookie.as_str())
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={setup_csrf}&code={cur_code}")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(setup_post.status(), StatusCode::OK);
    let full_cookie =
        extract_set_cookie_pair(setup_post.headers(), "__Host-bw_session").expect("rotated");
    let activated_html = String::from_utf8(
        setup_post
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8");
    // Grab first recovery code from <pre>...</pre>
    let pre_start = activated_html.find("<pre>").expect("pre") + 5;
    let pre_end = activated_html[pre_start..].find("</pre>").expect("/pre") + pre_start;
    let codes_text = &activated_html[pre_start..pre_end];
    let first_recovery = codes_text
        .lines()
        .next()
        .expect("line 1")
        .trim()
        .to_string();
    assert_eq!(first_recovery.len(), 14);

    // New rotated cookie can now access `/admin`
    let admin_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin")
                .header(header::COOKIE, full_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(admin_ok.status(), StatusCode::OK);

    // 4. Subsequent login triggers `/2fa` pending challenge!
    let login2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "identifier=admin2fa&password=admin-strong-pass-42",
                ))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(login2.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        login2
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/2fa")
    );
    let pending_raw_header = login2
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("pending set-cookie header");
    assert!(pending_raw_header.contains("SameSite=Strict"));
    assert!(pending_raw_header.contains("HttpOnly"));
    assert!(pending_raw_header.contains("Secure"));
    assert!(!pending_raw_header.contains("Domain="));
    let pending_cookie =
        extract_set_cookie_pair(login2.headers(), "__Host-bw_2fa_pending").expect("pending cookie");

    // Replaying `cur_code` from enrollment in the same step MUST BE REJECTED!
    let replay = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/2fa")
                .header(header::COOKIE, pending_cookie.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("code={cur_code}")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);

    // Using a valid single-use recovery code succeeds and grants session!
    let rec_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/2fa")
                .header(header::COOKIE, pending_cookie.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("code={first_recovery}")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(rec_ok.status(), StatusCode::SEE_OTHER);
    assert!(extract_set_cookie_pair(rec_ok.headers(), "__Host-bw_session").is_some());

    // Reusing same recovery code fails when attempting 5 bad logins -> invalidates challenge
    let login3 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "identifier=admin2fa&password=admin-strong-pass-42",
                ))
                .expect("req"),
        )
        .await
        .expect("res");
    let pending3 =
        extract_set_cookie_pair(login3.headers(), "__Host-bw_2fa_pending").expect("pending 3");
    for _ in 0..5 {
        let bad = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/2fa")
                    .header(header::COOKIE, pending3.as_str())
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(format!("code={first_recovery}")))
                    .expect("req"),
            )
            .await
            .expect("res");
        assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
    }
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn three_layer_anti_login_hammering_and_cooldown(pool: PgPool) {
    let pw = Zeroizing::new("real-user-secret-99".to_string());
    let hash = hash_password(&pw, Argon2Config::default()).expect("hash");
    let _user = UserRepo::create_user(
        &pool,
        NewUserInput {
            username: "targetuser".to_string(),
            display_name: "Target User".to_string(),
            email: "target@example.invalid".to_string(),
            password_hash: hash,
            password_scheme: PasswordScheme::Argon2id,
            status: AccountStatus::Active,
            primary_group_id: REGISTERED_GROUP_ID,
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("user");

    let state = AppState::build(test_config(), pool, None, false).expect("state");
    let app = build_router(state);

    let attacker_ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10));
    let owner_ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 25));

    // Layer B: 5 failed attempts from attacker_ip -> locks `(attacker_ip, targetuser)` with 429
    for _ in 0..5 {
        let mut req = Request::builder()
            .method("POST")
            .uri("/login")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("identifier=targetuser&password=wrong-guess-1"))
            .expect("req");
        req.extensions_mut().insert(PeerIp(attacker_ip));
        let res = app.clone().oneshot(req).await.expect("res");
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    // 6th attempt from attacker_ip hits Layer B -> 429 Retry-After
    let mut blocked = Request::builder()
        .method("POST")
        .uri("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(
            "identifier=targetuser&password=real-user-secret-99",
        ))
        .expect("req");
    blocked.extensions_mut().insert(PeerIp(attacker_ip));
    let res_b = app.clone().oneshot(blocked).await.expect("res");
    assert_eq!(res_b.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(res_b.headers().contains_key(header::RETRY_AFTER));

    // Legitimate owner from a DIFFERENT IP can STILL log in cleanly!
    let mut owner_ok = Request::builder()
        .method("POST")
        .uri("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(
            "identifier=targetuser&password=real-user-secret-99",
        ))
        .expect("req");
    owner_ok.extensions_mut().insert(PeerIp(owner_ip));
    let res_owner = app.clone().oneshot(owner_ok).await.expect("res");
    assert_eq!(res_owner.status(), StatusCode::SEE_OTHER);

    // Layer A: 10 failed attempts from same IP across *different* usernames -> per-IP 429
    let sprayer_ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 44));
    for i in 0..10 {
        let mut req = Request::builder()
            .method("POST")
            .uri("/login")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!("identifier=noone_{i}&password=wrong")))
            .expect("req");
        req.extensions_mut().insert(PeerIp(sprayer_ip));
        let res = app.clone().oneshot(req).await.expect("res");
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }
    let mut blocked_ip = Request::builder()
        .method("POST")
        .uri("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(
            "identifier=targetuser&password=real-user-secret-99",
        ))
        .expect("req");
    blocked_ip.extensions_mut().insert(PeerIp(sprayer_ip));
    let res_a = app.clone().oneshot(blocked_ip).await.expect("res");
    assert_eq!(res_a.status(), StatusCode::TOO_MANY_REQUESTS);

    // Layer C: 15 distributed failures across distinct IPs -> temporary distributed spray block
    // Note: attacker_ip already logged 5 failures against `targetuser`, so 10 more cross the 15-threshold.
    for i in 0..10u8 {
        let dist_ip = IpAddr::V4(Ipv4Addr::new(198, 51, 101, i + 1));
        let mut req = Request::builder()
            .method("POST")
            .uri("/login")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("identifier=targetuser&password=wrong"))
            .expect("req");
        req.extensions_mut().insert(PeerIp(dist_ip));
        let res = app.clone().oneshot(req).await.expect("res");
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }
    let fresh_ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 200));
    let mut blocked_c = Request::builder()
        .method("POST")
        .uri("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(
            "identifier=targetuser&password=real-user-secret-99",
        ))
        .expect("req");
    blocked_c.extensions_mut().insert(PeerIp(fresh_ip));
    let res_c = app.clone().oneshot(blocked_c).await.expect("res");
    assert_eq!(res_c.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn registration_modes_antispam_and_password_reset_revokes_sessions(pool: PgPool) {
    // 1. Closed registration -> 403
    SettingsRepo::set_raw(
        &pool,
        "registration.mode",
        serde_json::json!("closed"),
        None,
    )
    .await
    .expect("set closed");

    let state = AppState::build(test_config(), pool.clone(), None, false).expect("state");
    let form_hmac_key = state.form_hmac_key;
    let app = build_router(state);

    let closed_get = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/register")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(closed_get.status(), StatusCode::FORBIDDEN);

    // 2. Invite-only mode + anti-spam honeypot & single-use invite consumption
    SettingsRepo::set_raw(
        &pool,
        "registration.mode",
        serde_json::json!("invite_only"),
        None,
    )
    .await
    .expect("set invite_only");
    SettingsRepo::set_raw(
        &pool,
        "registration.require_email_verification",
        serde_json::json!(false),
        None,
    )
    .await
    .expect("no email verify");

    let raw_invite = "INVITE-ONE-TIME-XYZ";
    AuthRepo::create_invite_code(
        &pool,
        &sha256_bytes(raw_invite),
        "INVITE",
        None,
        None,
        Some(1),
        None,
    )
    .await
    .expect("invite");

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_secs();
    let ts_sig = sign_form_timestamp(&form_hmac_key, now_secs.saturating_sub(5));

    // Honeypot filled -> 400
    let bot_reg = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/register")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "username=botuser&email=bot%40example.invalid&password=a-strong-pass-12&invite_code={raw_invite}&website_hp=spam.example&issued_at_sig={ts_sig}"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(bot_reg.status(), StatusCode::BAD_REQUEST);

    // Valid invite registration -> 303 + session cookie
    let ok_reg = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/register")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "username=invited_1&email=invited1%40example.invalid&password=a-strong-pass-12&invite_code={raw_invite}&issued_at_sig={ts_sig}"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(ok_reg.status(), StatusCode::SEE_OTHER);
    let sess_cookie =
        extract_set_cookie_pair(ok_reg.headers(), "__Host-bw_session").expect("cookie");

    // Second registration reusing single-use invite fails (`400`)
    let dup_inv = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/register")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "username=invited_2&email=invited2%40example.invalid&password=a-strong-pass-12&invite_code={raw_invite}&issued_at_sig={ts_sig}"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(dup_inv.status(), StatusCode::BAD_REQUEST);

    // 3. Password reset confirmation revokes all active sessions!
    let created_user = UserRepo::find_by_username_or_email(&pool, "invited_1")
        .await
        .expect("find")
        .expect("exists");
    let raw_reset_tok = "reset-token-secret-xyz";
    AuthRepo::create_auth_token(
        &pool,
        &sha256_bytes(raw_reset_tok),
        created_user.user_id(),
        "password_reset",
        serde_json::json!({}),
        chrono::Utc::now() + chrono::Duration::hours(1),
    )
    .await
    .expect("create reset tok");

    let reset_confirm = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/password-reset/confirm")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "token={raw_reset_tok}&new_password=brand-new-strong-password-99"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(reset_confirm.status(), StatusCode::SEE_OTHER);

    // Existing session cookie must now be dead -> `302 /login`
    let after_reset = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, sess_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(after_reset.status(), StatusCode::FOUND);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn cookie_hardening_stale_login_sliding_refresh_and_password_rotation(pool: PgPool) {
    // Public-forum mode verifies that `Set-Cookie` responses still emit `Cache-Control: private, no-store`.
    let pw = Zeroizing::new("initial-strong-pass-77".to_string());
    let hash = hash_password(&pw, Argon2Config::default()).expect("hash");
    let user = UserRepo::create_user(
        &pool,
        NewUserInput {
            username: "cookieuser".to_string(),
            display_name: "Cookie User".to_string(),
            email: "cookieuser@example.invalid".to_string(),
            password_hash: hash,
            password_scheme: PasswordScheme::Argon2id,
            status: AccountStatus::Active,
            primary_group_id: GroupId(0),
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("create user");

    let state = AppState::build(test_config(), pool.clone(), None, true).expect("state");
    let app = build_router(state);

    // 1. Cross-origin POST /login is rejected (`403`)
    let xorigin_login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header(header::ORIGIN, "https://evil.example.net")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "identifier=cookieuser&password=initial-strong-pass-77",
                ))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(xorigin_login.status(), StatusCode::FORBIDDEN);

    // 2. Regression: submitting POST /login while carrying an expired/stale session cookie
    //    MUST NOT append a clearing `Set-Cookie` after the newly minted session cookie!
    let login_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::USER_AGENT, "BoardwrightAuditBrowser/1.0")
                .header(header::COOKIE, "__Host-bw_session=expired-old-token-xyz")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "identifier=cookieuser&password=initial-strong-pass-77",
                ))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(login_res.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        login_res
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    assert_eq!(
        login_res
            .headers()
            .get(header::VARY)
            .and_then(|v| v.to_str().ok()),
        Some("Cookie")
    );
    let session_set_cookies: Vec<String> = login_res
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter(|s| s.starts_with("__Host-bw_session="))
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(
        session_set_cookies.len(),
        1,
        "must emit exactly one fresh session cookie, never followed by Max-Age=0 clear: {session_set_cookies:?}"
    );
    assert!(!session_set_cookies[0].contains("Max-Age=0"));
    assert!(!session_set_cookies[0].contains("Domain="));

    let cookie1 =
        extract_set_cookie_pair(login_res.headers(), "__Host-bw_session").expect("session cookie");
    let raw_tok1 = cookie1
        .strip_prefix("__Host-bw_session=")
        .expect("strip prefix");
    let tok1_hash = sha256_bytes(raw_tok1);

    // Verify User-Agent was recorded on the session row.
    let sessions = UserRepo::list_user_sessions(&pool, user.user_id())
        .await
        .expect("list sessions");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].user_agent, "BoardwrightAuditBrowser/1.0");

    // 3. Duplicate-cookie resilience + sliding session refresh re-emits Set-Cookie Max-Age!
    sqlx::query("UPDATE sessions SET last_seen_at = NOW() - INTERVAL '2 hours' WHERE id = $1")
        .bind(&tok1_hash)
        .execute(&pool)
        .await
        .expect("backdate last_seen_at");

    let dup_and_slide = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings/account")
                .header(
                    header::COOKIE,
                    format!("__Host-bw_session=bogus-shadow; {cookie1}"),
                )
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(dup_and_slide.status(), StatusCode::OK);
    let refreshed_cookie = dup_and_slide
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("sliding refresh Set-Cookie");
    assert!(refreshed_cookie.starts_with(&format!("{cookie1};")));
    assert!(refreshed_cookie.contains("Max-Age="));
    assert!(!refreshed_cookie.contains("Max-Age=0"));

    // 4. Stale pending 2FA cookie is actively cleared with Max-Age=0 + Expires epoch on GET /2fa.
    let stale_2fa = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/2fa")
                .header(header::COOKIE, "__Host-bw_2fa_pending=expired-challenge")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(stale_2fa.status(), StatusCode::SEE_OTHER);
    let cleared_2fa = stale_2fa
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("cleared 2fa Set-Cookie");
    assert!(cleared_2fa.starts_with("__Host-bw_2fa_pending=;"));
    assert!(cleared_2fa.contains("SameSite=Strict"));
    assert!(cleared_2fa.contains("Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT"));

    // 5. Password change rotates the current session cookie and revokes the old token.
    let active_sess = UserRepo::get_active_session_by_hash(&pool, &tok1_hash)
        .await
        .expect("query sess")
        .expect("sess exists");
    let csrf1 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&active_sess.csrf_secret);
    let pw_change = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/account")
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::COOKIE, cookie1.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={csrf1}&action=password&current_password=initial-strong-pass-77&new_password=rotated-strong-pass-99"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(pw_change.status(), StatusCode::OK);
    let cookie2 = extract_set_cookie_pair(pw_change.headers(), "__Host-bw_session")
        .expect("rotated session cookie on password change");
    assert_ne!(
        cookie2, cookie1,
        "password change MUST rotate session token"
    );

    // Old cookie is revoked; new cookie works immediately.
    let with_old = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings/account")
                .header(header::COOKIE, cookie1.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(with_old.status(), StatusCode::SEE_OTHER);

    let with_new = app
        .oneshot(
            Request::builder()
                .uri("/settings/account")
                .header(header::COOKIE, cookie2.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(with_new.status(), StatusCode::OK);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn totp_hardening_setup_idempotency_step_up_disable_recovery_regen_and_lockout(pool: PgPool) {
    let pw = Zeroizing::new("member-2fa-strong-pass-88".to_string());
    let hash = hash_password(&pw, Argon2Config::default()).expect("hash");
    let user = UserRepo::create_user(
        &pool,
        NewUserInput {
            username: "totp_member".to_string(),
            display_name: "TOTP Member".to_string(),
            email: "totp_member@example.invalid".to_string(),
            password_hash: hash,
            password_scheme: PasswordScheme::Argon2id,
            status: AccountStatus::Active,
            primary_group_id: GroupId(0),
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("create user");

    let cfg = test_config();
    let totp_key_bytes = bw_web::config::validate_32byte_key(
        "security.totp_encryption_key",
        &cfg.security.totp_encryption_key,
    )
    .expect("key");
    let state = AppState::build(cfg, pool.clone(), None, false).expect("state");
    let app = build_router(state);

    // 1. Login and load GET /settings/account/2fa-setup twice -> MUST reuse same pending secret!
    let login1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "identifier=totp_member&password=member-2fa-strong-pass-88",
                ))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(login1.status(), StatusCode::SEE_OTHER);
    let sess_cookie1 =
        extract_set_cookie_pair(login1.headers(), "__Host-bw_session").expect("cookie1");

    let setup_get1 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings/account/2fa-setup")
                .header(header::COOKIE, sess_cookie1.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(setup_get1.status(), StatusCode::OK);
    assert_eq!(
        setup_get1
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    let setup_html1 = String::from_utf8(
        setup_get1
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8");
    let csrf1 = extract_hidden_input(&setup_html1, "_csrf").expect("csrf1");
    let rec_pending1 = AuthRepo::get_user_totp(&pool, user.user_id())
        .await
        .expect("totp")
        .expect("pending row");
    assert!(!rec_pending1.enabled);

    let setup_get2 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings/account/2fa-setup")
                .header(header::COOKIE, sess_cookie1.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(setup_get2.status(), StatusCode::OK);
    let rec_pending2 = AuthRepo::get_user_totp(&pool, user.user_id())
        .await
        .expect("totp")
        .expect("pending row");
    assert_eq!(
        rec_pending1.secret_encrypted, rec_pending2.secret_encrypted,
        "refreshing GET /2fa-setup must reuse pending secret so scanned QR codes stay in sync"
    );

    // 2. Enable 2FA with valid TOTP code -> rotates session & revokes old pre-2FA session
    let secret = decrypt_totp_secret(
        &totp_key_bytes,
        user.user_id(),
        &rec_pending1.secret_encrypted,
    )
    .expect("decrypt");
    let now_step = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_secs()
        / 30;
    let code_enable = totp_code_at(&secret, now_step);
    let setup_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/account/2fa-setup")
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::COOKIE, sess_cookie1.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={csrf1}&code={code_enable}")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(setup_post.status(), StatusCode::OK);
    let sess_cookie2 =
        extract_set_cookie_pair(setup_post.headers(), "__Host-bw_session").expect("rotated cookie");
    let setup_done_html = String::from_utf8(
        setup_post
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8");
    let pre_start = setup_done_html.find("<pre>").expect("pre") + 5;
    let pre_end = setup_done_html[pre_start..].find("</pre>").expect("end") + pre_start;
    let initial_codes: Vec<String> = setup_done_html[pre_start..pre_end]
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(initial_codes.len(), 10);

    let enabled_rec = AuthRepo::get_user_totp(&pool, user.user_id())
        .await
        .expect("totp")
        .expect("enabled row");
    assert!(enabled_rec.enabled);

    // 3. CRITICAL REGRESSION: Visiting GET /settings/account/2fa-setup when ALREADY enabled
    //    MUST NOT disable or overwrite active 2FA!
    let revisit_setup = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings/account/2fa-setup")
                .header(header::COOKIE, sess_cookie2.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(revisit_setup.status(), StatusCode::SEE_OTHER);
    let after_revisit = AuthRepo::get_user_totp(&pool, user.user_id())
        .await
        .expect("totp")
        .expect("still enabled");
    assert!(
        after_revisit.enabled,
        "GET /2fa-setup must never disable active 2FA"
    );
    assert_eq!(after_revisit.secret_encrypted, enabled_rec.secret_encrypted);

    // 4. Parallel pending 2FA challenge invalidation + per-account lockout on /2fa
    let chal_login1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "identifier=totp_member&password=member-2fa-strong-pass-88",
                ))
                .expect("req"),
        )
        .await
        .expect("res");
    let pending_a =
        extract_set_cookie_pair(chal_login1.headers(), "__Host-bw_2fa_pending").expect("pending_a");

    let chal_login2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "identifier=totp_member&password=member-2fa-strong-pass-88",
                ))
                .expect("req"),
        )
        .await
        .expect("res");
    let pending_b =
        extract_set_cookie_pair(chal_login2.headers(), "__Host-bw_2fa_pending").expect("pending_b");

    // First challenge must be revoked when second login created a fresh challenge
    let stale_a = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/2fa")
                .header(header::COOKIE, pending_a.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(stale_a.status(), StatusCode::SEE_OTHER);

    // 5 bad attempts on pending_b trigger per-account 2fa_acct lockout -> next challenge gets 429!
    for _ in 0..5 {
        let bad = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/2fa")
                    .header(header::ORIGIN, "https://community.example.com")
                    .header(header::COOKIE, pending_b.as_str())
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from("code=000000"))
                    .expect("req"),
            )
            .await
            .expect("req");
        assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
    }
    let chal_login3 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "identifier=totp_member&password=member-2fa-strong-pass-88",
                ))
                .expect("req"),
        )
        .await
        .expect("res");
    let pending_c =
        extract_set_cookie_pair(chal_login3.headers(), "__Host-bw_2fa_pending").expect("pending_c");
    let locked_2fa = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/2fa")
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::COOKIE, pending_c.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("code={}", initial_codes[0])))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(locked_2fa.status(), StatusCode::TOO_MANY_REQUESTS);

    // 5. Regenerate recovery codes requires valid password + TOTP code; replaces old codes
    let acct_get = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings/account")
                .header(header::COOKIE, sess_cookie2.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let acct_html = String::from_utf8(
        acct_get
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8");
    assert!(acct_html.contains("Unused recovery codes remaining: <strong>10</strong>"));
    let csrf2 = extract_hidden_input(&acct_html, "_csrf").expect("csrf2");

    // Step +1 code for regen (so it strictly advances beyond `now_step`)
    let code_regen = totp_code_at(&secret, now_step + 1);
    let regen_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/account")
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::COOKIE, sess_cookie2.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={csrf2}&action=regenerate_recovery_codes&current_password=member-2fa-strong-pass-88&totp_code={code_regen}"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(regen_res.status(), StatusCode::OK);
    let regen_html = String::from_utf8(
        regen_res
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8");
    let r_start = regen_html.find("<pre>").expect("regen pre") + 5;
    let r_end = regen_html[r_start..].find("</pre>").expect("regen end") + r_start;
    let new_codes: Vec<String> = regen_html[r_start..r_end]
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(new_codes.len(), 10);
    assert_ne!(new_codes[0], initial_codes[0]);

    // 6. Self-service disable_2fa REQUIRES current password + valid TOTP or recovery code
    let disable_no_auth = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/account")
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::COOKIE, sess_cookie2.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("_csrf={csrf2}&action=disable_2fa")))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(disable_no_auth.status(), StatusCode::OK);
    assert!(
        AuthRepo::get_user_totp(&pool, user.user_id())
            .await
            .expect("totp")
            .is_some_and(|t| t.enabled),
        "disable_2fa without step-up password + code must NOT disable 2FA"
    );

    // Disable with valid password + newly regenerated recovery code succeeds & rotates session!
    let disable_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings/account")
                .header(header::ORIGIN, "https://community.example.com")
                .header(header::COOKIE, sess_cookie2.as_str())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "_csrf={csrf2}&action=disable_2fa&current_password=member-2fa-strong-pass-88&totp_code={}",
                    new_codes[0]
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(disable_ok.status(), StatusCode::OK);
    assert!(
        AuthRepo::get_user_totp(&pool, user.user_id())
            .await
            .expect("totp")
            .is_none(),
        "2FA should be cleanly removed after valid step-up verification"
    );
    let sess_cookie3 = extract_set_cookie_pair(disable_ok.headers(), "__Host-bw_session")
        .expect("rotated session after disable_2fa");
    assert_ne!(sess_cookie3, sess_cookie2);
}
