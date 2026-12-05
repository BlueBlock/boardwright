use std::collections::HashMap;

use bw_core::types::{AccountStatus, BodyFormat, PasswordScheme};
use bw_import::collisions::{CollisionKind, resolve_user_collisions};
use bw_import::ir::ImportUser;
use chrono::{Duration, Utc};

fn mk_user(id: i64, username: &str, email: &str, post_count: i32, days_ago: i64) -> ImportUser {
    let now = Utc::now();
    ImportUser {
        id,
        username: username.to_string(),
        display_name: username.to_string(),
        email: email.to_string(),
        password_hash: String::new(),
        password_scheme: PasswordScheme::Disabled,
        status: AccountStatus::Active,
        primary_group_id: 0,
        additional_group_ids: Vec::new(),
        post_count,
        custom_title: String::new(),
        signature_raw: String::new(),
        signature_format: BodyFormat::SmfBbcode,
        avatar_url: None,
        totp_secret_raw: None,
        last_login_at: Some(now - Duration::days(days_ago)),
        created_at: now - Duration::days(30),
    }
}

#[test]
fn resolves_ci_username_and_email_collisions_deterministically() {
    let mut users = vec![
        mk_user(10, "alice", "shared@example.invalid", 5, 10),
        mk_user(20, "Alice", "unique20@example.invalid", 50, 2),
        mk_user(30, "bob", "SHARED@example.invalid", 12, 1),
        mk_user(40, "charlie", "", 1, 5),
    ];

    let summary = resolve_user_collisions(&mut users, &HashMap::new(), &HashMap::new());
    assert_eq!(summary.username_collisions, 1);
    assert_eq!(summary.email_collisions, 1);
    assert_eq!(summary.records.len(), 2);

    // User 20 had higher post_count (50 vs 5) so keeps "Alice" verbatim; user 10 gets suffixed.
    let u10 = users.iter().find(|u| u.id == 10).expect("u10");
    let u20 = users.iter().find(|u| u.id == 20).expect("u20");
    assert_eq!(u20.username, "Alice");
    assert_eq!(u10.username, "alice__dup_10");

    // User 30 had higher post_count (12 vs 5) so keeps "SHARED@example.invalid"; user 10 gets prefixed.
    assert_eq!(
        users.iter().find(|u| u.id == 30).expect("u30").email,
        "SHARED@example.invalid"
    );
    assert_eq!(u10.email, "dup_10+shared@example.invalid");

    // Empty email gets deterministic synthetic placeholder
    assert_eq!(
        users.iter().find(|u| u.id == 40).expect("u40").email,
        "user_40@imported.invalid"
    );
    assert!(
        summary
            .records
            .iter()
            .any(|r| r.user_id == 10 && r.kind == CollisionKind::Username)
    );
}
