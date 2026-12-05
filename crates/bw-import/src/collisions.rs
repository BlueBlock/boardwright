//! Deterministic case-insensitive collision resolver for legacy usernames and emails.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::ir::ImportUser;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionKind {
    Username,
    Email,
}

#[derive(Debug, Clone, Serialize)]
pub struct CollisionRecord {
    pub user_id: i64,
    pub kept_owner_user_id: i64,
    pub kind: CollisionKind,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct CollisionSummary {
    pub username_collisions: usize,
    pub email_collisions: usize,
    pub records: Vec<CollisionRecord>,
}

/// Resolves case-insensitive username & email collisions in-place, pre-populating any
/// existing PostgreSQL accounts (needed for `--delta` runs).
pub fn resolve_user_collisions(
    users: &mut [ImportUser],
    existing_usernames: &HashMap<String, i64>,
    existing_emails: &HashMap<String, i64>,
) -> CollisionSummary {
    let mut summary = CollisionSummary::default();

    // Highest priority first: post_count DESC, last_login_at DESC, id ASC.
    let mut order: Vec<usize> = (0..users.len()).collect();
    order.sort_by(|&a, &b| {
        let ua = &users[a];
        let ub = &users[b];
        ub.post_count
            .cmp(&ua.post_count)
            .then_with(|| {
                let la = ua.last_login_at.unwrap_or(DateTime::<Utc>::MIN_UTC);
                let lb = ub.last_login_at.unwrap_or(DateTime::<Utc>::MIN_UTC);
                lb.cmp(&la)
            })
            .then_with(|| ua.id.cmp(&ub.id))
    });

    let mut seen_usernames: HashMap<String, i64> = existing_usernames.clone();
    let mut seen_emails: HashMap<String, i64> = existing_emails.clone();
    let mut used_usernames: HashSet<String> = seen_usernames.keys().cloned().collect();
    let mut used_emails: HashSet<String> = seen_emails.keys().cloned().collect();

    for idx in order {
        let uid = users[idx].id;

        // 1. Username uniqueness (CI)
        let raw_uname = users[idx].username.trim().to_string();
        let base_uname = if raw_uname.is_empty() {
            format!("user_{uid}")
        } else {
            raw_uname
        };
        let lower_uname = base_uname.to_ascii_lowercase();
        if let Some(&owner_id) = seen_usernames.get(&lower_uname)
            && owner_id != uid
        {
            let mut candidate = format!("{base_uname}__dup_{uid}");
            let mut n = 1usize;
            while used_usernames.contains(&candidate.to_ascii_lowercase()) {
                n += 1;
                candidate = format!("{base_uname}__dup_{uid}_{n}");
            }
            used_usernames.insert(candidate.to_ascii_lowercase());
            users[idx].username = candidate;
            summary.username_collisions += 1;
            summary.records.push(CollisionRecord {
                user_id: uid,
                kept_owner_user_id: owner_id,
                kind: CollisionKind::Username,
            });
        } else {
            seen_usernames.insert(lower_uname.clone(), uid);
            used_usernames.insert(lower_uname);
            users[idx].username = base_uname;
        }

        // 2. Email uniqueness (CI)
        let raw_email = users[idx].email.trim().to_string();
        let base_email = if raw_email.is_empty() {
            format!("user_{uid}@imported.invalid")
        } else {
            raw_email
        };
        let lower_email = base_email.to_ascii_lowercase();
        if let Some(&owner_id) = seen_emails.get(&lower_email)
            && owner_id != uid
        {
            let mut candidate = format!("dup_{uid}+{base_email}");
            let mut n = 1usize;
            while used_emails.contains(&candidate.to_ascii_lowercase()) {
                n += 1;
                candidate = format!("dup_{uid}_{n}+{base_email}");
            }
            used_emails.insert(candidate.to_ascii_lowercase());
            users[idx].email = candidate;
            summary.email_collisions += 1;
            summary.records.push(CollisionRecord {
                user_id: uid,
                kept_owner_user_id: owner_id,
                kind: CollisionKind::Email,
            });
        } else {
            seen_emails.insert(lower_email.clone(), uid);
            used_emails.insert(lower_email);
            users[idx].email = base_email;
        }
    }

    summary
}
