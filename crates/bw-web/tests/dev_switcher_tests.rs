use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{AccountStatus, BodyFormat, GroupId, PasswordScheme, REGISTERED_GROUP_ID};
use bw_db::users::{NewUserInput, UserRepo};
use bw_web::config::AppConfig;
use bw_web::router::build_router;
use bw_web::state::AppState;
use http_body_util::BodyExt as _;
use sqlx::PgPool;
use tower::ServiceExt as _;
use zeroize::Zeroizing;

fn local_dev_config() -> AppConfig {
    let mut cfg = AppConfig::default();
    cfg.server.bind = "127.0.0.1:8080".to_string();
    cfg.site.public_url = "http://127.0.0.1:8080".to_string();
    cfg.site.base_path = "/".to_string();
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

async fn body_text(res: axum::response::Response) -> String {
    let bytes = res
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[test]
fn dev_switcher_loopback_validation() {
    let mut cfg = local_dev_config();
    assert!(cfg.validate_dev_switcher_loopback().is_ok());

    cfg.site.public_url = "http://localhost:8080".to_string();
    assert!(cfg.validate_dev_switcher_loopback().is_ok());

    cfg.server.bind = "0.0.0.0:8080".to_string();
    assert!(cfg.validate_dev_switcher_loopback().is_err());

    cfg.server.bind = "127.0.0.1:8080".to_string();
    cfg.site.public_url = "https://community.example.com".to_string();
    assert!(cfg.validate_dev_switcher_loopback().is_err());
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn dev_switcher_disabled_by_default_and_loopback_switch_flow(pool: PgPool) {
    let pw = Zeroizing::new("synthetic-dev-password".to_string());
    let pw_hash = hash_password(&pw, Argon2Config::default()).expect("hash");

    UserRepo::create_user(
        &pool,
        NewUserInput {
            username: "admin".to_string(),
            display_name: "Site Admin".to_string(),
            email: "admin@example.invalid".to_string(),
            password_hash: pw_hash.clone(),
            password_scheme: PasswordScheme::Argon2id,
            status: AccountStatus::Active,
            primary_group_id: GroupId(1),
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("create admin");

    UserRepo::create_user(
        &pool,
        NewUserInput {
            username: "member_0001".to_string(),
            display_name: "Member 0001".to_string(),
            email: "member_0001@example.invalid".to_string(),
            password_hash: pw_hash,
            password_scheme: PasswordScheme::Argon2id,
            status: AccountStatus::Active,
            primary_group_id: REGISTERED_GROUP_ID,
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("create member");

    // 1. Disabled by default: no header dropdown and /__dev/switch-user is not mounted (404).
    let off_state = AppState::build(local_dev_config(), pool.clone(), None, true).expect("state");
    let off_app = build_router(off_state);

    let home_off = off_app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).expect("r"))
        .await
        .expect("res");
    assert_eq!(home_off.status(), StatusCode::OK);
    let home_off_html = body_text(home_off).await;
    assert!(!home_off_html.contains("bw-dev-switcher"));
    assert!(!home_off_html.contains("/__dev/switch-user"));

    let post_off = off_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/__dev/switch-user")
                .header(header::ORIGIN, "http://127.0.0.1:8080")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("username=admin"))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(post_off.status(), StatusCode::NOT_FOUND);

    // 2. Enabled on loopback: dropdown rendered, cross-origin rejected, seamless switching works.
    let on_state = AppState::build(local_dev_config(), pool, None, true)
        .expect("state")
        .with_dev_switcher(true);
    on_state.refresh_dev_switcher_users().await;
    let on_app = build_router(on_state);

    let home_on = on_app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).expect("r"))
        .await
        .expect("res");
    assert_eq!(home_on.status(), StatusCode::OK);
    let home_on_html = body_text(home_on).await;
    assert!(home_on_html.contains("bw-dev-switcher"));
    assert!(home_on_html.contains("admin (Admin)"));
    assert!(home_on_html.contains("member_0001 (Member)"));

    let xorigin = on_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/__dev/switch-user")
                .header(header::ORIGIN, "https://evil.example.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("username=admin"))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(xorigin.status(), StatusCode::FORBIDDEN);

    let sw_admin = on_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/__dev/switch-user")
                .header(header::ORIGIN, "http://127.0.0.1:8080")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("username=admin&return_to=%2Fadmin"))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(sw_admin.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        sw_admin
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/admin")
    );
    let admin_cookie =
        extract_set_cookie_pair(sw_admin.headers(), "bw_session").expect("admin cookie");

    let admin_ok = on_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin")
                .header(header::COOKIE, admin_cookie.as_str())
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(admin_ok.status(), StatusCode::OK);

    // Switching from admin -> regular member while on /admin falls back to / and revokes admin access.
    let sw_member = on_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/__dev/switch-user")
                .header(header::COOKIE, admin_cookie.as_str())
                .header(header::ORIGIN, "http://127.0.0.1:8080")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("username=member_0001&return_to=%2Fadmin"))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(sw_member.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        sw_member
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/")
    );
    let member_cookie =
        extract_set_cookie_pair(sw_member.headers(), "bw_session").expect("member cookie");

    let admin_denied = on_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin")
                .header(header::COOKIE, member_cookie.as_str())
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(admin_denied.status(), StatusCode::FORBIDDEN);

    let member_home = on_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, member_cookie.as_str())
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(member_home.status(), StatusCode::OK);
    let member_home_html = body_text(member_home).await;
    assert!(member_home_html.contains("Sign Out"));
    assert!(member_home_html.contains("<option value=\"member_0001\" selected>"));

    // Switching to Guest ("") clears cookie and redirects out of /settings/profile to /.
    let sw_guest = on_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/__dev/switch-user")
                .header(header::COOKIE, member_cookie.as_str())
                .header(header::ORIGIN, "http://127.0.0.1:8080")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("username=&return_to=%2Fsettings%2Fprofile"))
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(sw_guest.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        sw_guest
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/")
    );
    let cleared = extract_set_cookie_pair(sw_guest.headers(), "bw_session").expect("clear cookie");
    assert_eq!(cleared, "bw_session=");
}
