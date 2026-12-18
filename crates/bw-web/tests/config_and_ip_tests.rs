use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use axum::http::{HeaderMap, HeaderValue, header};
use bw_web::auth_middleware::{
    CookieSameSite, build_clear_cookie, build_clear_cookie_with_same_site, build_set_cookie,
    build_set_cookie_with_same_site, extract_cookies, pending_2fa_cookie_name,
    response_sets_cookie, session_cookie_name,
};
use bw_web::client_ip::ClientIpResolver;
use bw_web::config::{AppConfig, validate_32byte_key};
use bw_web::url::{AppUrl, normalize_base_path, parse_id_and_slug, slugify};

#[test]
fn base_path_and_app_url_generation() {
    assert_eq!(normalize_base_path("").expect("empty"), "");
    assert_eq!(normalize_base_path("/").expect("root"), "");
    assert_eq!(normalize_base_path("/forum/").expect("forum"), "/forum");
    assert_eq!(
        normalize_base_path("community/board/").expect("nested"),
        "/community/board"
    );
    assert!(normalize_base_path("/forum?bad").is_err());
    assert!(normalize_base_path("/forum/../x").is_err());

    let subpath_urls = AppUrl::from_config(
        "https://community.example.com/forum",
        "/forum/",
        "https://cdn.example.com",
        "",
    )
    .expect("app url");
    assert!(subpath_urls.is_https());
    assert_eq!(subpath_urls.cookie_path(), "/forum/");
    assert_eq!(subpath_urls.url_for("/"), "/forum/");
    assert_eq!(
        subpath_urls.url_for("/topics/42-hello"),
        "/forum/topics/42-hello"
    );
    assert_eq!(
        subpath_urls.asset_url("app.js"),
        "https://cdn.example.com/forum/assets/app.js"
    );
    assert_eq!(
        subpath_urls.theme_asset_url("retro-bbs", "assets/theme.css"),
        "https://cdn.example.com/forum/themes/retro-bbs/assets/theme.css"
    );

    // Safe `next` open-redirect defense
    assert!(subpath_urls.is_safe_next_url("/forum/topics/10"));
    assert!(!subpath_urls.is_safe_next_url("//evil.example/phish"));
    assert!(!subpath_urls.is_safe_next_url("https://evil.example/"));
    assert!(!subpath_urls.is_safe_next_url("javascript:alert(1)"));
    assert!(!subpath_urls.is_safe_next_url("/forum/topics\r\nSet-Cookie: a=b"));
    assert!(!subpath_urls.is_safe_next_url("/outside-base"));
}

#[test]
fn slugify_and_id_parsing_rules() {
    assert_eq!(
        slugify("Hello, World! Rust & PostgreSQL 16."),
        "hello-world-rust-postgresql-16"
    );
    assert_eq!(slugify("🎉🚀"), "");
    assert_eq!(
        parse_id_and_slug("1234-hello-world"),
        Some((1234, Some("hello-world")))
    );
    assert_eq!(parse_id_and_slug("1234"), Some((1234, None)));
    assert_eq!(parse_id_and_slug("not-an-id"), None);
}

#[test]
fn fail_fast_config_validation() {
    let mut cfg = AppConfig::default();
    assert!(cfg.validate(false).is_ok());

    // Requiring secrets fails on default/empty keys
    assert!(cfg.validate(true).is_err());

    // Non-peer client_ip_header with empty trusted_proxies must fail
    cfg.network.client_ip_header = "cf-connecting-ip".to_string();
    cfg.network.trusted_proxies.clear();
    assert!(cfg.validate(false).is_err());

    // Valid configuration passes
    cfg.network.trusted_proxies = vec!["127.0.0.1/32".to_string()];
    cfg.database.url = "postgres://u:p@127.0.0.1:5432/db".to_string();
    cfg.security.totp_encryption_key =
        "v1:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();
    cfg.security.webhook_encryption_key =
        "v1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_string();
    assert!(cfg.validate(true).is_ok());
    assert!(validate_32byte_key("k", "v1:short").is_err());
}

#[test]
fn client_ip_resolver_blocks_spoofing_from_untrusted_peers() {
    let cf_resolver = ClientIpResolver::new(
        &["127.0.0.1/32".to_string(), "173.245.48.0/20".to_string()],
        "cf-connecting-ip",
    )
    .expect("resolver");

    let mut headers = HeaderMap::new();
    headers.insert(
        "cf-connecting-ip",
        HeaderValue::from_static("198.51.100.77"),
    );

    // Untrusted direct peer attempting to spoof CF-Connecting-IP -> ignored!
    let attacker_peer = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 99));
    assert_eq!(cf_resolver.resolve(attacker_peer, &headers), attacker_peer);

    // Trusted Cloudflare edge peer -> header honored!
    let cf_peer = IpAddr::V4(Ipv4Addr::new(173, 245, 48, 5));
    assert_eq!(
        cf_resolver.resolve(cf_peer, &headers),
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77))
    );

    // X-Forwarded-For right-to-left untrusted hop walk
    let xff_resolver = ClientIpResolver::new(
        &["127.0.0.1/32".to_string(), "10.0.0.0/8".to_string()],
        "x-forwarded-for",
    )
    .expect("xff");
    let mut xff_headers = HeaderMap::new();
    xff_headers.insert(
        "x-forwarded-for",
        HeaderValue::from_static("1.2.3.4, 198.51.100.55, 10.0.0.12"),
    );
    let local_proxy = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x7f00, 0x0001)); // ::ffff:127.0.0.1
    assert_eq!(
        xff_resolver.resolve(local_proxy, &xff_headers),
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, 55))
    );
}

#[test]
fn cookie_names_attributes_and_duplicate_extraction() {
    let https_root =
        AppUrl::from_config("https://community.example.com", "", "", "").expect("https root");
    let https_sub = AppUrl::from_config("https://community.example.com/forum", "/forum", "", "")
        .expect("https sub");
    let http_dev = AppUrl::from_config("http://127.0.0.1:8080", "", "", "").expect("http dev");

    assert_eq!(session_cookie_name(&https_root), "__Host-bw_session");
    assert_eq!(
        pending_2fa_cookie_name(&https_root),
        "__Host-bw_2fa_pending"
    );
    assert_eq!(session_cookie_name(&https_sub), "__Secure-bw_session");
    assert_eq!(
        pending_2fa_cookie_name(&https_sub),
        "__Secure-bw_2fa_pending"
    );
    assert_eq!(session_cookie_name(&http_dev), "bw_session");
    assert_eq!(pending_2fa_cookie_name(&http_dev), "bw_2fa_pending");

    let root_set = build_set_cookie(&https_root, "__Host-bw_session", "tok123", 3600);
    assert_eq!(
        root_set,
        "__Host-bw_session=tok123; Path=/; HttpOnly; SameSite=Lax; Max-Age=3600; Secure"
    );
    assert!(!root_set.contains("Domain="));

    let pending_set = build_set_cookie_with_same_site(
        &https_root,
        "__Host-bw_2fa_pending",
        "ch123",
        300,
        CookieSameSite::Strict,
    );
    assert_eq!(
        pending_set,
        "__Host-bw_2fa_pending=ch123; Path=/; HttpOnly; SameSite=Strict; Max-Age=300; Secure"
    );

    let sub_clear = build_clear_cookie(&https_sub, "__Secure-bw_session");
    assert_eq!(
        sub_clear,
        "__Secure-bw_session=; Path=/forum/; HttpOnly; SameSite=Lax; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Secure"
    );
    assert!(!sub_clear.contains("Domain="));

    let http_clear =
        build_clear_cookie_with_same_site(&http_dev, "bw_2fa_pending", CookieSameSite::Strict);
    assert_eq!(
        http_clear,
        "bw_2fa_pending=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT"
    );
    assert!(!http_clear.contains("Secure"));

    // Duplicate cookie extraction is bounded and deduplicated.
    let mut hdrs = HeaderMap::new();
    hdrs.insert(
        header::COOKIE,
        HeaderValue::from_static("bw_session=stale; bw_session=stale; bw_session=valid; bw_session=extra; bw_session=overflow"),
    );
    assert_eq!(
        extract_cookies(&hdrs, "bw_session", 3),
        vec![
            "stale".to_string(),
            "valid".to_string(),
            "extra".to_string()
        ]
    );

    let mut resp_hdrs = HeaderMap::new();
    resp_hdrs.append(
        header::SET_COOKIE,
        HeaderValue::from_str(&root_set).expect("hv"),
    );
    assert!(response_sets_cookie(&resp_hdrs, "__Host-bw_session"));
    assert!(!response_sets_cookie(&resp_hdrs, "__Host-bw_2fa_pending"));
}

#[test]
fn recovery_codes_support_user_binding_and_keyring_rotation() {
    use bw_core::crypto::{SecretCipherSuite, SecretKeyring};
    use bw_core::totp::{
        hash_recovery_code, hash_recovery_code_v2, normalize_recovery_code,
        recovery_code_candidate_hashes,
    };
    use bw_core::types::UserId;

    let old_key = [0x11u8; 32];
    let new_key = [0x22u8; 32];
    let rotated_ring = SecretKeyring::with_fallbacks(
        new_key,
        vec![old_key],
        SecretCipherSuite::CascadeAes256GcmXChaCha20V2,
    );

    let sample = "ABCD-2345-EFGH";
    assert_eq!(
        normalize_recovery_code(" abcd 2345-efgh "),
        Some("ABCD2345EFGH".to_string())
    );
    assert_eq!(normalize_recovery_code("short"), None);

    // User-bound v2 digests differ across users even for the same code.
    let v2_u1_old = hash_recovery_code_v2(&old_key, UserId(1), sample);
    let v2_u2_old = hash_recovery_code_v2(&old_key, UserId(2), sample);
    assert_ne!(v2_u1_old, v2_u2_old);

    // Legacy v1 digest under old key AND v2 digest under old key both remain verifiable after key rotation!
    let v1_old = hash_recovery_code(&old_key, sample);
    let candidates_u1 = recovery_code_candidate_hashes(&rotated_ring, UserId(1), "abcd2345efgh");
    assert!(candidates_u1.contains(&v2_u1_old));
    assert!(candidates_u1.contains(&v1_old));
    assert!(!candidates_u1.contains(&v2_u2_old));
}
