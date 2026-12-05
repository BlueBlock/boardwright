use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use axum::http::{HeaderMap, HeaderValue};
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
