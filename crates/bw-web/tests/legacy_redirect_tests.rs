use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, PasswordScheme, REGISTERED_GROUP_ID,
};
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::users::{NewUserInput, UserRepo};
use bw_web::config::AppConfig;
use bw_web::legacy_redirect::{LegacySmfTarget, parse_smf_legacy_query};
use bw_web::router::build_router;
use bw_web::state::AppState;
use sqlx::PgPool;
use tower::ServiceExt as _;

fn cfg_with_paths(base_path: &str, legacy_paths: &[&str]) -> AppConfig {
    let mut cfg = AppConfig::default();
    cfg.site.public_url = "https://community.example.com".to_string();
    cfg.site.base_path = base_path.to_string();
    cfg.site.legacy_base_paths = legacy_paths.iter().map(|s| (*s).to_string()).collect();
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

#[test]
fn parses_smf_semicolon_and_ampersand_queries() {
    assert_eq!(
        parse_smf_legacy_query("topic=123.msg456"),
        Some(LegacySmfTarget::TopicMsg {
            topic_id: 123,
            post_id: 456
        })
    );
    assert_eq!(
        parse_smf_legacy_query("topic=123.new"),
        Some(LegacySmfTarget::TopicUnread { topic_id: 123 })
    );
    assert_eq!(
        parse_smf_legacy_query("topic=123.40"),
        Some(LegacySmfTarget::TopicPage {
            topic_id: 123,
            offset: 40
        })
    );
    assert_eq!(
        parse_smf_legacy_query("board=7.50"),
        Some(LegacySmfTarget::BoardPage {
            board_id: 7,
            offset: 50
        })
    );
    assert_eq!(
        parse_smf_legacy_query("action=dlattach;topic=10.0;attach=999"),
        Some(LegacySmfTarget::Attachment { attach_id: 999 })
    );
    assert_eq!(
        parse_smf_legacy_query("action=profile&u=42"),
        Some(LegacySmfTarget::Profile { user_id: Some(42) })
    );
    assert_eq!(
        parse_smf_legacy_query("action=search2;search=rust+sqlx"),
        Some(LegacySmfTarget::Search {
            query: Some("rust sqlx".to_string())
        })
    );
    assert_eq!(
        parse_smf_legacy_query("action=unreadreplies"),
        Some(LegacySmfTarget::UnreadReplies)
    );
    assert_eq!(
        parse_smf_legacy_query("action=pm"),
        Some(LegacySmfTarget::Pm)
    );
    assert_eq!(
        parse_smf_legacy_query("action=who"),
        Some(LegacySmfTarget::Who)
    );
    assert_eq!(
        parse_smf_legacy_query("action=stats"),
        Some(LegacySmfTarget::Stats)
    );
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn legacy_redirects_honor_subpaths_merged_topics_and_private_guard(pool: PgPool) {
    let author = UserRepo::create_user(
        &pool,
        NewUserInput {
            username: "admin".to_string(),
            display_name: "Site Admin".to_string(),
            email: "admin@example.invalid".to_string(),
            password_hash: "disabled".to_string(),
            password_scheme: PasswordScheme::Disabled,
            status: AccountStatus::Active,
            primary_group_id: REGISTERED_GROUP_ID,
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("author");
    let cat = ForumRepo::create_category(&pool, "General", "general", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Tech Talk",
        "tech-talk",
        "",
        1,
        true,
    )
    .await
    .expect("board");

    let (topic, post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: author.user_id(),
            author_name_snapshot: "admin".to_string(),
            title: "My Old SMF Thread".to_string(),
            slug: "my-old-smf-thread".to_string(),
            body_raw: "Body".to_string(),
            body_format: bw_core::types::BodyFormat::SmfBbcode,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    sqlx::query(
        "INSERT INTO legacy_id_map (source_kind, legacy_id, target_id)
         VALUES ('merged_topic', 9999, $1)",
    )
    .bind(topic.id)
    .execute(&pool)
    .await
    .expect("merged map");

    // 1. Public forum mode with subpath `/community` and legacy path `/forum`
    let pub_state = AppState::build(
        cfg_with_paths("/community", &["/forum"]),
        pool.clone(),
        None,
        true,
    )
    .expect("state");
    let pub_app = build_router(pub_state);

    let r_msg = pub_app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/forum/index.php?topic={}.msg{}",
                    topic.id, post.id
                ))
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(r_msg.status(), StatusCode::MOVED_PERMANENTLY);
    assert_eq!(
        r_msg
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some(format!("/community/posts/{}", post.id).as_str())
    );

    let r_merged = pub_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/community/index.php?topic=9999.40")
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(r_merged.status(), StatusCode::MOVED_PERMANENTLY);
    assert_eq!(
        r_merged
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some(format!("/community/topics/{}-my-old-smf-thread?page=3", topic.id).as_str())
    );

    let r_att = pub_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/forum/?action=dlattach;topic=1.0;attach=777")
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(r_att.status(), StatusCode::MOVED_PERMANENTLY);
    assert_eq!(
        r_att
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/community/attachments/777")
    );

    // 2. Private forum mode (`allow_guest_access = false`): must redirect unauthenticated guest to
    // `/login?next=...` WITHOUT leaking topic slug!
    let priv_state =
        AppState::build(cfg_with_paths("/", &["/forum"]), pool, None, false).expect("state");
    let priv_app = build_router(priv_state);

    let r_priv = priv_app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/index.php?topic={}", topic.id))
                .body(Body::empty())
                .expect("r"),
        )
        .await
        .expect("res");
    assert_eq!(r_priv.status(), StatusCode::FOUND);
    let loc = r_priv
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .expect("loc");
    assert!(loc.starts_with("/login?next="), "got {loc}");
    assert!(!loc.contains("my-old-smf-thread"), "slug leaked in {loc}");
}
