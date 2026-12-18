use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{AccountStatus, BodyFormat, GroupId, PasswordScheme};
use bw_db::users::{NewUserInput, UserRepo};
use bw_web::auth_middleware::sha256_bytes;
use bw_web::config::AppConfig;
use bw_web::router::build_router;
use bw_web::state::AppState;
use bw_web::themes::{ThemeRegistry, ThemeResolutionInput};
use bw_web::url::AppUrl;
use chrono::{Duration, Utc};
use http_body_util::BodyExt as _;
use sqlx::PgPool;
use tempfile::TempDir;
use tower::ServiceExt as _;
use zeroize::Zeroizing;

fn repo_themes_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("themes")
}

#[test]
fn theme_registry_inherits_templates_and_detects_cycles() {
    let urls = Arc::new(
        AppUrl::from_config("https://forum.example.com/forum", "/forum", "", "").expect("urls"),
    );
    let registry = ThemeRegistry::load(Some(&repo_themes_dir()), urls.clone(), HashMap::new())
        .expect("load repo themes");

    assert!(registry.has_theme("default"));
    assert!(registry.has_theme("retro-bbs"));

    // Resolve retro-bbs explicitly via admin live preview
    let preview = registry.resolve_theme(&ThemeResolutionInput {
        is_admin_route: false,
        viewer_is_admin: true,
        preview_theme: Some("retro-bbs"),
        preview_scheme: Some("green-phosphor"),
        site_default_theme: "default",
        site_default_scheme: "auto",
        ..Default::default()
    });
    assert_eq!(preview.id, "retro-bbs");
    assert_eq!(preview.color_scheme, "green-phosphor");
    assert_eq!(preview.stylesheets.len(), 2);

    // Render home.html under retro-bbs -> inherits layouts/base.html from default
    // while using `[NEW]` from retro-bbs/macros/icons.html!
    let html = registry
        .render(
            "retro-bbs",
            "pages/home.html",
            serde_json::json!({
                "site": { "name": "Test Forum", "tagline": "Testing" },
                "theme": preview,
                "page_title": "Index",
                "message": "Hello CRT",
                "csp_nonce": "nonce123",
                "viewer_authenticated": false,
                "viewer_is_admin": false,
            }),
        )
        .expect("render retro-bbs");
    assert!(html.contains("[NEW]"));
    assert!(html.contains("data-theme-id=\"retro-bbs\""));
    assert!(html.contains("/forum/themes/retro-bbs/assets/theme.css"));

    // Non-admin preview attempt is ignored; /admin/* isolates to default theme
    let isolated = registry.resolve_theme(&ThemeResolutionInput {
        is_admin_route: true,
        viewer_is_admin: true,
        preview_theme: Some("retro-bbs"),
        board_override_theme: Some("retro-bbs"),
        board_lock_override: true,
        user_theme: Some("retro-bbs"),
        allow_user_selection: true,
        site_default_theme: "retro-bbs",
        site_default_scheme: "amber-crt",
        ..Default::default()
    });
    assert_eq!(isolated.id, "default");

    // Tempdir test for missing parent & cycle rejection
    let tmp = TempDir::new().expect("tempdir");
    let theme_a = tmp.path().join("theme-a");
    let theme_b = tmp.path().join("theme-b");
    std::fs::create_dir_all(&theme_a).expect("mkdir a");
    std::fs::create_dir_all(&theme_b).expect("mkdir b");
    std::fs::write(
        theme_a.join("theme.toml"),
        "id = \"theme-a\"\nname = \"A\"\nversion = \"1\"\nextends = \"theme-b\"\nengine_compat = \"1\"\n",
    )
    .expect("write a");
    std::fs::write(
        theme_b.join("theme.toml"),
        "id = \"theme-b\"\nname = \"B\"\nversion = \"1\"\nextends = \"theme-a\"\nengine_compat = \"1\"\n",
    )
    .expect("write b");

    assert!(ThemeRegistry::load(Some(tmp.path()), urls.clone(), HashMap::new()).is_err());

    std::fs::write(
        theme_b.join("theme.toml"),
        "id = \"theme-b\"\nname = \"B\"\nversion = \"1\"\nextends = \"nonexistent\"\nengine_compat = \"1\"\n",
    )
    .expect("write missing parent");
    assert!(ThemeRegistry::load(Some(tmp.path()), urls, HashMap::new()).is_err());
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn subpath_routing_assets_security_headers_and_readiness(pool: PgPool) {
    let mut cfg = AppConfig::default();
    cfg.site.public_url = "https://community.example.com/forum".to_string();
    cfg.site.base_path = "/forum/".to_string();
    cfg.theme.themes_dir = repo_themes_dir();

    // Seed an active admin user (with TOTP already enabled or no require_2fa) for admin preview tests
    let pw = Zeroizing::new("admin-secret-pass-42".to_string());
    let hash = hash_password(&pw, Argon2Config::default()).expect("hash");
    let admin = UserRepo::create_user(
        &pool,
        NewUserInput {
            username: "siteadmin".to_string(),
            display_name: "Site Admin".to_string(),
            email: "admin@example.invalid".to_string(),
            password_hash: hash,
            password_scheme: PasswordScheme::Argon2id,
            status: AccountStatus::Active,
            primary_group_id: GroupId(1),
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("create admin");
    let admin_sess_raw = "admin-test-session-token-123";
    UserRepo::create_session(
        &pool,
        &sha256_bytes(admin_sess_raw),
        admin.user_id(),
        &[1u8; 32],
        false,
        false,
        None,
        "test",
        Utc::now() + Duration::hours(1),
        Utc::now() + Duration::days(7),
    )
    .await
    .expect("create admin session");
    let admin_cookie = format!("__Secure-bw_session={admin_sess_raw}");

    let state = AppState::build(cfg, pool, None, true).expect("build state");
    let app = build_router(state.clone());

    // 1. Subpath root `/forum/` SSR + security headers + public referrer policy
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/forum/")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("response");
    assert_eq!(res.status(), StatusCode::OK);

    let headers = res.headers().clone();
    assert_eq!(
        headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        headers
            .get(header::X_FRAME_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    assert_eq!(
        headers
            .get(header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("strict-origin-when-cross-origin")
    );
    assert!(headers.contains_key(header::STRICT_TRANSPORT_SECURITY));

    let csp = headers
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .expect("csp");
    let body_bytes = res.into_body().collect().await.expect("body").to_bytes();
    let html = String::from_utf8(body_bytes.to_vec()).expect("utf8");
    assert!(html.contains("/forum/themes/default/assets/theme.css"));

    // Extract CSP nonce and ensure rendered `<script nonce="...">` matches header exactly!
    let nonce_marker = "'nonce-";
    let start = csp.find(nonce_marker).expect("nonce in csp") + nonce_marker.len();
    let end = csp[start..].find('\'').expect("closing quote") + start;
    let header_nonce = &csp[start..end];
    assert!(html.contains(&format!("<script nonce=\"{header_nonce}\">")));

    // 2. Non-admin preview_theme=retro-bbs is ignored; authenticated admin preview renders retro-bbs
    let ignored_preview = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/forum/?preview_theme=retro-bbs")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let body_ignored = String::from_utf8(
        ignored_preview
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8");
    assert!(body_ignored.contains("data-theme-id=\"default\""));

    let admin_preview = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/forum/?preview_theme=retro-bbs&preview_scheme=amber-crt")
                .header(header::COOKIE, admin_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(
        admin_preview
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    let body_preview = String::from_utf8(
        admin_preview
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8");
    assert!(body_preview.contains("data-theme-id=\"retro-bbs\""));
    assert!(body_preview.contains("[NEW]"));

    // 3. `/forum/admin` isolates to default theme (even with preview_theme & admin cookie)
    let admin_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/forum/admin?preview_theme=retro-bbs")
                .header(header::COOKIE, admin_cookie.as_str())
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(admin_res.status(), StatusCode::OK);
    let body_admin = String::from_utf8(
        admin_res
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8");
    assert!(body_admin.contains("data-theme-id=\"default\""));

    // 4. Theme asset serving & traversal/template sandboxing
    let css_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/forum/themes/retro-bbs/assets/theme.css")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(css_res.status(), StatusCode::OK);
    assert!(
        css_res
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("text/css"))
    );

    let traversal_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/forum/themes/retro-bbs/assets/../theme.toml")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert!(
        traversal_res.status() == StatusCode::BAD_REQUEST
            || traversal_res.status() == StatusCode::NOT_FOUND
    );

    // 5. Health & Readiness probes (both at `/forum/*` and root)
    for path in ["/forum/healthz", "/healthz", "/forum/readyz", "/readyz"] {
        let probe = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("res");
        assert_eq!(probe.status(), StatusCode::OK, "probe {path}");
    }

    // Draining / shutting down flips /readyz -> 503 while /healthz stays 200
    state.set_shutting_down(true);
    let draining = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/forum/readyz")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(draining.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn hot_reload_themes_updates_registry_in_place(pool: PgPool) {
    let tmp = TempDir::new().expect("tempdir");
    let custom_dir = tmp.path().join("custom");
    std::fs::create_dir_all(custom_dir.join("pages")).expect("mkdir");
    std::fs::write(
        custom_dir.join("theme.toml"),
        "id = \"custom\"\nname = \"Custom V1\"\nversion = \"0.1.0\"\nextends = \"default\"\nengine_compat = \"1\"\n",
    )
    .expect("manifest");
    std::fs::write(custom_dir.join("pages/home.html"), "<div>VERSION_ONE</div>").expect("tpl");

    let mut cfg = AppConfig::default();
    cfg.theme.themes_dir = tmp.path().to_path_buf();
    let state = AppState::build(cfg, pool, None, true).expect("state");

    let v1 = state
        .themes
        .load()
        .render("custom", "pages/home.html", serde_json::json!({}))
        .expect("render v1");
    assert_eq!(v1, "<div>VERSION_ONE</div>");

    std::fs::write(custom_dir.join("pages/home.html"), "<div>VERSION_TWO</div>").expect("tpl2");
    let count = state.reload_themes().expect("reload");
    assert_eq!(count, 2);

    let v2 = state
        .themes
        .load()
        .render("custom", "pages/home.html", serde_json::json!({}))
        .expect("render v2");
    assert_eq!(v2, "<div>VERSION_TWO</div>");
}
