//! In-memory Layer A per-IP rate limit buckets and PostgreSQL Layer B/C lockout helpers.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use bw_db::users::{AuthLockoutRecord, UserRepo};
use chrono::Utc;
use sqlx::PgPool;

const MAX_TRACKED_IPS: usize = 50_000;
const LOGIN_IP_WINDOW: Duration = Duration::from_secs(15 * 60);
const LOGIN_IP_MAX_FAILS: usize = 10;

const REGISTER_IP_WINDOW: Duration = Duration::from_secs(60 * 60);
const REGISTER_IP_MAX_ATTEMPTS: usize = 5;

const TWO_FA_IP_WINDOW: Duration = Duration::from_secs(15 * 60);
const TWO_FA_IP_MAX_ATTEMPTS: usize = 15;

pub const LOCKOUT_WINDOW_SECS: i64 = 15 * 60;
pub const LAYER_B_SCHEDULE: &[(i32, i64)] = &[(5, 60), (8, 300), (12, 900), (16, 3600)];
pub const LAYER_C_SCHEDULE: &[(i32, i64)] = &[(15, 900)];

#[derive(Debug, Default)]
pub struct AuthRateLimiter {
    login_ip_failures: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
    register_ip_attempts: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
    two_fa_ip_attempts: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
}

impl AuthRateLimiter {
    #[must_use]
    pub fn check_ip_login_limit(&self, ip: IpAddr) -> Option<u64> {
        let now = Instant::now();
        let mut map = self
            .login_ip_failures
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        check_bucket(&mut map, ip, now, LOGIN_IP_WINDOW, LOGIN_IP_MAX_FAILS)
    }

    pub fn record_ip_login_failure(&self, ip: IpAddr) {
        let now = Instant::now();
        let mut map = self
            .login_ip_failures
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        push_bucket(&mut map, ip, now, LOGIN_IP_WINDOW);
    }

    pub fn check_and_record_ip_register(&self, ip: IpAddr) -> Option<u64> {
        let now = Instant::now();
        let mut map = self
            .register_ip_attempts
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        check_and_push(
            &mut map,
            ip,
            now,
            REGISTER_IP_WINDOW,
            REGISTER_IP_MAX_ATTEMPTS,
        )
    }

    pub fn check_and_record_ip_2fa(&self, ip: IpAddr) -> Option<u64> {
        let now = Instant::now();
        let mut map = self
            .two_fa_ip_attempts
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        check_and_push(&mut map, ip, now, TWO_FA_IP_WINDOW, TWO_FA_IP_MAX_ATTEMPTS)
    }
}

#[must_use]
pub fn scope_key_ip_acct(ip: IpAddr, lower_ident: &str) -> String {
    format!("ip_acct:{ip}:{lower_ident}")
}

#[must_use]
pub fn scope_key_acct(lower_ident: &str) -> String {
    format!("acct:{lower_ident}")
}

#[must_use]
pub fn scope_key_2fa_acct(user_id: i64) -> String {
    format!("2fa_acct:{user_id}")
}

pub async fn record_2fa_account_failure(pool: &PgPool, user_id: i64) -> Option<u64> {
    let key = scope_key_2fa_acct(user_id);
    let rec =
        UserRepo::record_escalating_lockout(pool, &key, LOCKOUT_WINDOW_SECS, LAYER_B_SCHEDULE)
            .await
            .ok();
    rec.as_ref().and_then(remaining_lock_seconds)
}

pub async fn check_db_lockout(pool: &PgPool, scope_key: &str) -> Option<u64> {
    let rec = UserRepo::get_lockout(pool, scope_key)
        .await
        .ok()
        .flatten()?;
    remaining_lock_seconds(&rec)
}

pub async fn record_layer_b_and_c_failure(
    pool: &PgPool,
    ip: IpAddr,
    lower_ident: &str,
) -> (Option<u64>, Option<u64>) {
    let b_key = scope_key_ip_acct(ip, lower_ident);
    let c_key = scope_key_acct(lower_ident);

    let b_rec =
        UserRepo::record_escalating_lockout(pool, &b_key, LOCKOUT_WINDOW_SECS, LAYER_B_SCHEDULE)
            .await
            .ok();
    let b_rem = b_rec.as_ref().and_then(remaining_lock_seconds);
    if let Some(secs) = b_rem {
        tracing::warn!(
            event = "auth.lockout_triggered",
            client_ip = %ip,
            lockout_scope = "ip_acct",
            retry_after_seconds = secs,
            "per-(IP, account) login cooldown active"
        );
    }

    let c_rec =
        UserRepo::record_escalating_lockout(pool, &c_key, LOCKOUT_WINDOW_SECS, LAYER_C_SCHEDULE)
            .await
            .ok();
    let c_rem = c_rec.as_ref().and_then(remaining_lock_seconds);
    if let Some(secs) = c_rem {
        tracing::warn!(
            event = "security.login_spray",
            client_ip = %ip,
            lockout_scope = "acct",
            retry_after_seconds = secs,
            "distributed login spray guard triggered"
        );
    }

    (b_rem, c_rem)
}

fn remaining_lock_seconds(rec: &AuthLockoutRecord) -> Option<u64> {
    let until = rec.locked_until?;
    let secs = (until - Utc::now()).num_seconds();
    if secs > 0 { Some(secs as u64) } else { None }
}

fn check_bucket(
    map: &mut HashMap<IpAddr, VecDeque<Instant>>,
    ip: IpAddr,
    now: Instant,
    window: Duration,
    max_events: usize,
) -> Option<u64> {
    let q = map.get_mut(&ip)?;
    prune(q, now, window);
    if q.len() >= max_events
        && let Some(oldest) = q.front()
    {
        let retry = window.saturating_sub(now.saturating_duration_since(*oldest));
        return Some(retry.as_secs().max(1));
    }
    None
}

fn push_bucket(
    map: &mut HashMap<IpAddr, VecDeque<Instant>>,
    ip: IpAddr,
    now: Instant,
    window: Duration,
) {
    if map.len() >= MAX_TRACKED_IPS && !map.contains_key(&ip) {
        map.clear();
    }
    let q = map.entry(ip).or_default();
    prune(q, now, window);
    q.push_back(now);
}

fn check_and_push(
    map: &mut HashMap<IpAddr, VecDeque<Instant>>,
    ip: IpAddr,
    now: Instant,
    window: Duration,
    max_events: usize,
) -> Option<u64> {
    if let Some(retry) = check_bucket(map, ip, now, window, max_events) {
        return Some(retry);
    }
    push_bucket(map, ip, now, window);
    None
}

fn prune(q: &mut VecDeque<Instant>, now: Instant, window: Duration) {
    while let Some(front) = q.front() {
        if now.saturating_duration_since(*front) >= window {
            q.pop_front();
        } else {
            break;
        }
    }
}
