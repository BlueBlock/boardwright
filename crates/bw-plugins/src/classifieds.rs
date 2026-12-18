//! First-party `bw-classifieds` plugin (`PLG-003`):
//! Opt-in Classifieds / Marketplace Board Mode with structured listing fields
//! (Price, Currency, Location, Condition, Status: `For Sale` / `Want to Buy` / `Pending` / `Sold` / `Expired`),
//! filterable board pills, clean `Sold` strikethrough + optional auto-lock, and optional expiry reminders.
//!
//! Strictly zero payment processor lock-in.

use std::collections::HashMap;

use async_trait::async_trait;
use bw_core::plugin::{BoardwrightPlugin, PluginJobDef, PluginMetadata, PluginMigration};
use bw_core::types::{BoardId, TopicId};
use bw_db::error::DbError;
use chrono::{DateTime, Duration, Utc};
use sqlx::{FromRow, PgPool};

pub const CLASSIFIED_STATUSES: &[(&str, &str)] = &[
    ("for_sale", "For Sale"),
    ("want_to_buy", "Want to Buy"),
    ("pending", "Pending"),
    ("sold", "Sold"),
    ("expired", "Expired"),
];

pub const CLASSIFIED_CONDITIONS: &[&str] = &[
    "New",
    "Like New",
    "Used - Excellent",
    "Used - Good",
    "Used - Fair",
    "For Parts / Repair",
];

#[derive(Debug, Clone, FromRow)]
pub struct ClassifiedBoardConfig {
    pub board_id: i64,
    pub enabled: bool,
    pub default_currency: String,
    pub default_expiry_days: i32,
    pub auto_lock_on_sold: bool,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ClassifiedListingRecord {
    pub topic_id: i64,
    pub board_id: i64,
    pub status: String,
    pub price_cents: Option<i64>,
    pub currency: String,
    pub location: String,
    pub item_condition: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub expiry_reminded_at: Option<DateTime<Utc>>,
    pub sold_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ClassifiedDirectoryRow {
    pub topic_id: i64,
    pub topic_title: String,
    pub topic_slug: String,
    pub board_id: i64,
    pub board_name: String,
    pub board_slug: String,
    pub author_name_snapshot: String,
    pub is_locked: bool,
    pub status: String,
    pub price_cents: Option<i64>,
    pub currency: String,
    pub location: String,
    pub item_condition: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct UpsertListingInput<'a> {
    pub topic_id: TopicId,
    pub board_id: BoardId,
    pub status: &'a str,
    pub price_cents: Option<i64>,
    pub currency: &'a str,
    pub location: &'a str,
    pub item_condition: &'a str,
    pub expires_in_days: Option<i32>,
}

pub struct ClassifiedsPlugin {
    pub pool: PgPool,
}

impl ClassifiedsPlugin {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl BoardwrightPlugin for ClassifiedsPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            id: "classifieds",
            name: "Classifieds / Marketplace Boards",
            version: "1.0.0",
            description: "Designate boards as structured Classifieds boards with Price, Currency, Location, Condition, Status transitions, board filters, and expiry reminders.",
            default_enabled: false,
        }
    }

    fn migrations(&self) -> Vec<PluginMigration> {
        vec![PluginMigration {
            version: 1,
            sql: "CREATE TABLE IF NOT EXISTS plg_classifieds_boards (
                board_id            BIGINT PRIMARY KEY REFERENCES boards(id) ON DELETE CASCADE,
                enabled             BOOLEAN NOT NULL DEFAULT TRUE,
                default_currency    TEXT NOT NULL DEFAULT 'USD',
                default_expiry_days INTEGER NOT NULL DEFAULT 30 CHECK (default_expiry_days >= 0 AND default_expiry_days <= 365),
                auto_lock_on_sold   BOOLEAN NOT NULL DEFAULT TRUE,
                updated_at          TIMESTAMPTZ NOT NULL DEFAULT NOW()
            );

            CREATE TABLE IF NOT EXISTS plg_classifieds_listings (
                topic_id           BIGINT PRIMARY KEY REFERENCES topics(id) ON DELETE CASCADE,
                board_id           BIGINT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
                status             TEXT NOT NULL DEFAULT 'for_sale' CHECK (status IN ('for_sale', 'want_to_buy', 'pending', 'sold', 'expired')),
                price_cents        BIGINT CHECK (price_cents IS NULL OR price_cents >= 0),
                currency           TEXT NOT NULL DEFAULT 'USD',
                location           TEXT NOT NULL DEFAULT '',
                item_condition     TEXT NOT NULL DEFAULT '',
                expires_at         TIMESTAMPTZ,
                expiry_reminded_at TIMESTAMPTZ,
                sold_at            TIMESTAMPTZ,
                updated_at         TIMESTAMPTZ NOT NULL DEFAULT NOW()
            );
            CREATE INDEX IF NOT EXISTS idx_plg_classifieds_board_status
                ON plg_classifieds_listings (board_id, status, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_plg_classifieds_expiry
                ON plg_classifieds_listings (expires_at)
                WHERE status IN ('for_sale', 'want_to_buy', 'pending') AND expires_at IS NOT NULL;

            INSERT INTO scheduled_tasks (task_key, display_name, description, enabled, interval_seconds, next_run_at)
            VALUES (
                'classifieds_expiry_sweep',
                'Classifieds Expiry Sweep & Reminders (PLG-003)',
                'Sends 48-hour expiry reminders to listing authors and marks past-due classifieds listings expired when the classifieds plugin is enabled.',
                TRUE,
                3600,
                NOW() + INTERVAL '10 minutes'
            )
            ON CONFLICT (task_key) DO NOTHING;",
        }]
    }

    fn job_handlers(&self) -> Vec<PluginJobDef> {
        vec![PluginJobDef {
            kind: "classifieds.expiry_sweep".to_string(),
            interval_seconds: Some(3600),
        }]
    }
}

/// Normalizes a classifieds status string to a canonical allowlisted value.
#[must_use]
pub fn normalize_status(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "for_sale" | "fs" | "for sale" => Some("for_sale"),
        "want_to_buy" | "wtb" | "want to buy" => Some("want_to_buy"),
        "pending" => Some("pending"),
        "sold" => Some("sold"),
        "expired" => Some("expired"),
        _ => None,
    }
}

/// Returns the human-readable status label.
#[must_use]
pub fn status_label(status: &str) -> &'static str {
    match status {
        "for_sale" => "For Sale",
        "want_to_buy" => "Want to Buy",
        "pending" => "Pending",
        "sold" => "Sold",
        "expired" => "Expired",
        _ => "Listing",
    }
}

/// Normalizes a currency code to 3 uppercase ASCII letters (fallback `"USD"`).
#[must_use]
pub fn normalize_currency(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .take(3)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if cleaned.len() == 3 {
        cleaned
    } else {
        "USD".to_string()
    }
}

/// Parses a human decimal price string (e.g., `"149.95"`, `"$200"`, `"0"`) into non-negative cents.
/// Returns `Ok(None)` when empty (meaning "Make Offer / Negotiable"), `Err` on invalid input.
pub fn parse_price_cents(raw: &str) -> Result<Option<i64>, String> {
    let stripped = raw
        .trim()
        .trim_start_matches(['$', '€', '£', '¥'])
        .replace(',', "");
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.starts_with('-') {
        return Err("Price cannot be negative.".to_string());
    }
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.len() > 2 {
        return Err("Invalid price format.".to_string());
    }
    let whole: i64 = if parts[0].is_empty() {
        0
    } else {
        parts[0]
            .parse::<i64>()
            .map_err(|_| "Price must be a valid number.".to_string())?
    };
    let frac: i64 = if parts.len() == 2 && !parts[1].is_empty() {
        let f = parts[1];
        if f.len() > 2 || !f.bytes().all(|b| b.is_ascii_digit()) {
            return Err("Price supports at most 2 decimal places.".to_string());
        }
        let parsed = f
            .parse::<i64>()
            .map_err(|_| "Invalid decimal cents.".to_string())?;
        if f.len() == 1 { parsed * 10 } else { parsed }
    } else {
        0
    };
    let cents = whole
        .checked_mul(100)
        .and_then(|w| w.checked_add(frac))
        .ok_or_else(|| "Price is too large.".to_string())?;
    if cents > 100_000_000_000 {
        return Err("Price exceeds maximum allowed value.".to_string());
    }
    Ok(Some(cents))
}

/// Formats `price_cents` + `currency` into a clean display badge label.
#[must_use]
pub fn format_price_label(price_cents: Option<i64>, currency: &str) -> String {
    let cur = normalize_currency(currency);
    match price_cents {
        None => "Make Offer".to_string(),
        Some(0) => "Free".to_string(),
        Some(cents) => {
            let whole = cents / 100;
            let rem = cents % 100;
            let sym = match cur.as_str() {
                "USD" => "$",
                "EUR" => "€",
                "GBP" => "£",
                _ => "",
            };
            if sym.is_empty() {
                if rem == 0 {
                    format!("{cur} {whole}")
                } else {
                    format!("{cur} {whole}.{rem:02}")
                }
            } else if rem == 0 {
                format!("{sym}{whole} {cur}")
            } else {
                format!("{sym}{whole}.{rem:02} {cur}")
            }
        }
    }
}

pub struct ClassifiedsRepo;

impl ClassifiedsRepo {
    pub async fn get_board_config(
        pool: &PgPool,
        board_id: BoardId,
    ) -> Result<Option<ClassifiedBoardConfig>, DbError> {
        let row = sqlx::query_as::<_, ClassifiedBoardConfig>(
            "SELECT board_id, enabled, default_currency, default_expiry_days,
                    auto_lock_on_sold, updated_at
             FROM plg_classifieds_boards
             WHERE board_id = $1",
        )
        .bind(board_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    pub async fn list_board_configs(pool: &PgPool) -> Result<Vec<ClassifiedBoardConfig>, DbError> {
        let rows = sqlx::query_as::<_, ClassifiedBoardConfig>(
            "SELECT board_id, enabled, default_currency, default_expiry_days,
                    auto_lock_on_sold, updated_at
             FROM plg_classifieds_boards
             ORDER BY board_id ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn upsert_board_config(
        pool: &PgPool,
        board_id: BoardId,
        enabled: bool,
        default_currency: &str,
        default_expiry_days: i32,
        auto_lock_on_sold: bool,
    ) -> Result<ClassifiedBoardConfig, DbError> {
        let cur = normalize_currency(default_currency);
        let row = sqlx::query_as::<_, ClassifiedBoardConfig>(
            "INSERT INTO plg_classifieds_boards (
                board_id, enabled, default_currency, default_expiry_days, auto_lock_on_sold, updated_at
             )
             VALUES ($1, $2, $3, $4, $5, NOW())
             ON CONFLICT (board_id) DO UPDATE SET
                enabled = EXCLUDED.enabled,
                default_currency = EXCLUDED.default_currency,
                default_expiry_days = EXCLUDED.default_expiry_days,
                auto_lock_on_sold = EXCLUDED.auto_lock_on_sold,
                updated_at = NOW()
             RETURNING board_id, enabled, default_currency, default_expiry_days,
                       auto_lock_on_sold, updated_at",
        )
        .bind(board_id.0)
        .bind(enabled)
        .bind(cur)
        .bind(default_expiry_days.clamp(0, 365))
        .bind(auto_lock_on_sold)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    pub async fn get_listing(
        pool: &PgPool,
        topic_id: TopicId,
    ) -> Result<Option<ClassifiedListingRecord>, DbError> {
        let row = sqlx::query_as::<_, ClassifiedListingRecord>(
            "SELECT topic_id, board_id, status, price_cents, currency,
                    location, item_condition, expires_at, expiry_reminded_at,
                    sold_at, updated_at
             FROM plg_classifieds_listings
             WHERE topic_id = $1",
        )
        .bind(topic_id.0)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    pub async fn get_listings_for_topics(
        pool: &PgPool,
        topic_ids: &[i64],
    ) -> Result<HashMap<i64, ClassifiedListingRecord>, DbError> {
        if topic_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query_as::<_, ClassifiedListingRecord>(
            "SELECT topic_id, board_id, status, price_cents, currency,
                    location, item_condition, expires_at, expiry_reminded_at,
                    sold_at, updated_at
             FROM plg_classifieds_listings
             WHERE topic_id = ANY($1)",
        )
        .bind(topic_ids)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().map(|r| (r.topic_id, r)).collect())
    }

    pub async fn upsert_listing(
        pool: &PgPool,
        input: UpsertListingInput<'_>,
    ) -> Result<ClassifiedListingRecord, DbError> {
        let status = normalize_status(input.status).unwrap_or("for_sale");
        let currency = normalize_currency(input.currency);
        let expires_at = input
            .expires_in_days
            .filter(|&d| d > 0)
            .map(|d| Utc::now() + Duration::days(i64::from(d.min(365))));
        let sold_at = if status == "sold" {
            Some(Utc::now())
        } else {
            None
        };

        let row = sqlx::query_as::<_, ClassifiedListingRecord>(
            "INSERT INTO plg_classifieds_listings (
                topic_id, board_id, status, price_cents, currency,
                location, item_condition, expires_at, sold_at, updated_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, NOW())
             ON CONFLICT (topic_id) DO UPDATE SET
                board_id = EXCLUDED.board_id,
                status = EXCLUDED.status,
                price_cents = EXCLUDED.price_cents,
                currency = EXCLUDED.currency,
                location = EXCLUDED.location,
                item_condition = EXCLUDED.item_condition,
                expires_at = COALESCE(EXCLUDED.expires_at, plg_classifieds_listings.expires_at),
                sold_at = CASE WHEN EXCLUDED.status = 'sold' THEN COALESCE(plg_classifieds_listings.sold_at, NOW()) ELSE NULL END,
                updated_at = NOW()
             RETURNING topic_id, board_id, status, price_cents, currency,
                       location, item_condition, expires_at, expiry_reminded_at,
                       sold_at, updated_at",
        )
        .bind(input.topic_id.0)
        .bind(input.board_id.0)
        .bind(status)
        .bind(input.price_cents)
        .bind(currency)
        .bind(input.location.trim().chars().take(120).collect::<String>())
        .bind(input.item_condition.trim().chars().take(60).collect::<String>())
        .bind(expires_at)
        .bind(sold_at)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    pub async fn update_status(
        pool: &PgPool,
        topic_id: TopicId,
        new_status: &str,
        auto_lock_on_sold: bool,
    ) -> Result<Option<ClassifiedListingRecord>, DbError> {
        let Some(status) = normalize_status(new_status) else {
            return Ok(None);
        };
        let mut tx = pool.begin().await?;
        let row = sqlx::query_as::<_, ClassifiedListingRecord>(
            "UPDATE plg_classifieds_listings
             SET status = $2,
                 sold_at = CASE WHEN $2 = 'sold' THEN COALESCE(sold_at, NOW()) ELSE NULL END,
                 updated_at = NOW()
             WHERE topic_id = $1
             RETURNING topic_id, board_id, status, price_cents, currency,
                       location, item_condition, expires_at, expiry_reminded_at,
                       sold_at, updated_at",
        )
        .bind(topic_id.0)
        .bind(status)
        .fetch_optional(&mut *tx)
        .await?;

        if row.is_some() && status == "sold" && auto_lock_on_sold {
            sqlx::query("UPDATE topics SET is_locked = TRUE WHERE id = $1")
                .bind(topic_id.0)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(row)
    }

    /// Returns RBAC-filtered classifieds listings across all enabled classifieds boards.
    pub async fn list_directory(
        pool: &PgPool,
        allowed_boards: &[BoardId],
        status_filter: Option<&str>,
        board_filter: Option<i64>,
        search_q: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ClassifiedDirectoryRow>, DbError> {
        if allowed_boards.is_empty() {
            return Ok(Vec::new());
        }
        let allowed_ids: Vec<i64> = allowed_boards.iter().map(|b| b.0).collect();
        let norm_status = status_filter.and_then(normalize_status);
        let q_like = search_q
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.to_ascii_lowercase()));

        let rows = sqlx::query_as::<_, ClassifiedDirectoryRow>(
            "SELECT l.topic_id, t.title AS topic_title, t.slug AS topic_slug,
                    l.board_id, b.name AS board_name, b.slug AS board_slug,
                    t.author_name_snapshot, t.is_locked,
                    l.status, l.price_cents, l.currency, l.location,
                    l.item_condition, l.expires_at, t.created_at
             FROM plg_classifieds_listings l
             JOIN plg_classifieds_boards cb ON cb.board_id = l.board_id AND cb.enabled = TRUE
             JOIN topics t ON t.id = l.topic_id
             JOIN boards b ON b.id = l.board_id
             WHERE l.board_id = ANY($1)
               AND t.deleted_at IS NULL
               AND t.is_approved = TRUE
               AND ($2::text IS NULL OR l.status = $2)
               AND ($3::bigint IS NULL OR l.board_id = $3)
               AND ($4::text IS NULL OR LOWER(t.title) LIKE $4 OR LOWER(l.location) LIKE $4)
             ORDER BY (l.status IN ('sold', 'expired')) ASC, t.last_post_at DESC, l.topic_id DESC
             LIMIT $5 OFFSET $6",
        )
        .bind(&allowed_ids)
        .bind(norm_status)
        .bind(board_filter)
        .bind(q_like)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Expires past-due active listings and sends 48-hour in-app reminders for soon-expiring ones.
    /// Returns `(expired_count, reminded_count)`.
    pub async fn sweep_expiries_and_reminders(pool: &PgPool) -> Result<(u64, u64), DbError> {
        let expired = sqlx::query(
            "UPDATE plg_classifieds_listings
             SET status = 'expired', updated_at = NOW()
             WHERE status IN ('for_sale', 'want_to_buy', 'pending')
               AND expires_at IS NOT NULL
               AND expires_at <= NOW()",
        )
        .execute(pool)
        .await?
        .rows_affected();

        let soon: Vec<(i64, Option<i64>, String)> = sqlx::query_as(
            "SELECT l.topic_id, t.author_id, t.title
             FROM plg_classifieds_listings l
             JOIN topics t ON t.id = l.topic_id
             WHERE l.status IN ('for_sale', 'want_to_buy', 'pending')
               AND l.expires_at IS NOT NULL
               AND l.expires_at > NOW()
               AND l.expires_at <= NOW() + INTERVAL '48 hours'
               AND l.expiry_reminded_at IS NULL
               AND t.deleted_at IS NULL
             LIMIT 100",
        )
        .fetch_all(pool)
        .await?;

        let mut reminded = 0u64;
        for (topic_id, author_id, title) in soon {
            if let Some(uid) = author_id {
                sqlx::query(
                    "INSERT INTO notifications (user_id, kind, actor_id, target_type, target_id, payload)
                     VALUES ($1, 'classifieds_expiring', NULL, 'topic', $2, $3)",
                )
                .bind(uid)
                .bind(topic_id)
                .bind(serde_json::json!({ "title": title }))
                .execute(pool)
                .await?;
            }
            sqlx::query(
                "UPDATE plg_classifieds_listings
                 SET expiry_reminded_at = NOW()
                 WHERE topic_id = $1",
            )
            .bind(topic_id)
            .execute(pool)
            .await?;
            reminded += 1;
        }

        Ok((expired, reminded))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_prices_accurately() {
        assert_eq!(parse_price_cents(""), Ok(None));
        assert_eq!(parse_price_cents("0"), Ok(Some(0)));
        assert_eq!(parse_price_cents("$1,250.50"), Ok(Some(125_050)));
        assert_eq!(parse_price_cents("49.5"), Ok(Some(4950)));
        assert!(parse_price_cents("-5").is_err());
        assert!(parse_price_cents("12.345").is_err());

        assert_eq!(format_price_label(None, "USD"), "Make Offer");
        assert_eq!(format_price_label(Some(0), "USD"), "Free");
        assert_eq!(format_price_label(Some(125_050), "usd"), "$1250.50 USD");
        assert_eq!(format_price_label(Some(4000), "EUR"), "€40 EUR");
        assert_eq!(format_price_label(Some(9900), "CAD"), "CAD 99");
    }

    #[test]
    fn normalizes_statuses_and_currencies() {
        assert_eq!(normalize_status("For Sale"), Some("for_sale"));
        assert_eq!(normalize_status("wtb"), Some("want_to_buy"));
        assert_eq!(normalize_status("sold"), Some("sold"));
        assert_eq!(normalize_status("unknown"), None);
        assert_eq!(normalize_currency("gbp"), "GBP");
        assert_eq!(normalize_currency("12"), "USD");
    }
}
