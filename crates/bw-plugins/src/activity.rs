//! First-party `bw-activity` plugin: daily/monthly rollups, 5-minute online presence sampling,
//! all-time per-board history, 7x24 posting rhythm heatmap, pure-SVG charts, and admin CSV export.

use std::fmt::Write as _;

use async_trait::async_trait;
use bw_core::plugin::{
    BoardwrightPlugin, DomainEvent, PluginError, PluginMetadata, PluginMigration,
    PluginPermissionDef,
};
use bw_db::error::DbError;
use bw_db::presence::{ONLINE_WINDOW_MINUTES, PresenceRepo};
use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};

pub const ACTIVITY_PAGE_TEMPLATE: &str = r#"{% extends "layouts/base.html" %}
{% block content %}
<section class="bw-panel" style="padding: 16px;">
  <h1>Community Activity ({{ days }}-Day History)</h1>
  <p>Total posts: {{ total_posts }} &middot; Topics: {{ total_topics }} &middot; Avg daily authors: {{ avg_active_users }}</p>
  <div class="bw-sparkline">{{ sparkline_svg | safe }}</div>
</section>
{% endblock %}"#;

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct DailyActivityPoint {
    pub day: NaiveDate,
    pub posts_count: i32,
    pub topics_count: i32,
    pub active_users_count: i32,
    pub new_users_count: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct BoardActivitySummary {
    pub board_id: i64,
    pub name: String,
    pub slug: String,
    pub posts_count: i64,
    pub topics_count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActivityPanelSummary {
    pub days: i32,
    pub total_posts: i64,
    pub total_topics: i64,
    pub avg_active_users: i64,
    pub total_new_users: i64,
    pub sparkline_svg: String,
    pub daily: Vec<DailyActivityPoint>,
    pub top_boards: Vec<BoardActivitySummary>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct OnlineSamplePoint {
    pub sampled_at: DateTime<Utc>,
    pub members_online: i32,
    pub hidden_online: i32,
    pub guests_online: i32,
    pub spiders_online: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SamplerHealth {
    pub last_sampled_at: Option<DateTime<Utc>>,
    pub total_samples: i64,
    pub months_indexed: i64,
    pub board_months_indexed: i64,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TopPosterEntry {
    pub user_id: i64,
    pub username: String,
    pub display_name: String,
    pub posts_count: i64,
    pub topics_count: i64,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct MonthlyActivityRow {
    pub year_month: String,
    pub posts_count: i32,
    pub topics_count: i32,
    pub active_users_count: i32,
    pub new_users_count: i32,
    pub peak_members_online: i32,
    pub avg_members_online: f32,
    pub is_frozen: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct MonthlyHistorySummary {
    pub months: Vec<MonthlyActivityRow>,
    pub available_years: Vec<i32>,
    pub selected_year: Option<i32>,
    pub total_posts: i64,
    pub total_topics: i64,
    pub total_new_users: i64,
    pub frozen_months_count: usize,
    pub chart_svg: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BoardBreakdownRow {
    pub board_id: i64,
    pub name: String,
    pub slug: String,
    pub posts_count: i64,
    pub topics_count: i64,
    pub active_users_count: i64,
    pub share_pct: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BoardMonthlyDetail {
    pub board_id: i64,
    pub board_name: String,
    pub board_slug: String,
    pub months: Vec<MonthlyActivityRow>,
    pub total_posts: i64,
    pub total_topics: i64,
    pub peak_month: Option<String>,
    pub peak_month_posts: i32,
    pub top_posters: Vec<TopPosterEntry>,
    pub chart_svg: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct HeatmapCell {
    pub hour_utc: i16,
    pub posts_count: i64,
    pub level: u8, // 0..=4 intensity bucket
}

#[derive(Debug, Clone, Serialize)]
pub struct HeatmapDayRow {
    pub day_index: i16,
    pub day_label: &'static str,
    pub total_posts: i64,
    pub cells: Vec<HeatmapCell>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RhythmHeatmap {
    pub rows: Vec<HeatmapDayRow>,
    pub hour_totals: Vec<i64>,
    pub total_posts: i64,
    pub max_cell_posts: i64,
    pub peak_day_label: String,
    pub peak_hour_label: String,
    pub quietest_hour_label: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryRebuildSummary {
    pub monthly_forum_rows: u64,
    pub monthly_board_rows: u64,
    pub heatmap_rows: u64,
    pub daily_rows: u64,
}

pub struct ActivityPlugin {
    pub pool: PgPool,
}

impl ActivityPlugin {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl BoardwrightPlugin for ActivityPlugin {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            id: "activity",
            name: "Community Activity",
            version: "2.0.0",
            description: "Online presence sampling, daily/monthly history, per-board analytics, 7x24 posting rhythm heatmap, pure-SVG charts, and admin CSV export.",
            default_enabled: true,
        }
    }

    fn migrations(&self) -> Vec<PluginMigration> {
        vec![PluginMigration {
            version: 1,
            sql: "CREATE TABLE IF NOT EXISTS plg_activity_daily (
                day                DATE NOT NULL,
                board_id           BIGINT NOT NULL DEFAULT 0,
                posts_count        INTEGER NOT NULL DEFAULT 0,
                topics_count       INTEGER NOT NULL DEFAULT 0,
                active_users_count INTEGER NOT NULL DEFAULT 0,
                new_users_count    INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (day, board_id)
            )",
        }]
    }

    fn permissions(&self) -> Vec<PluginPermissionDef> {
        Vec::new()
    }

    fn templates(&self) -> Vec<(&'static str, &'static str)> {
        vec![("pages/activity.html", ACTIVITY_PAGE_TEMPLATE)]
    }

    async fn on_event(&self, event: &DomainEvent) -> Result<(), PluginError> {
        if matches!(
            event,
            DomainEvent::PostCreated { .. } | DomainEvent::TopicCreated { .. }
        ) {
            let _ = ActivityRepo::rollup_daily(&self.pool, 1).await;
            let _ = ActivityRepo::refresh_current_month(&self.pool).await;
        }
        Ok(())
    }
}

pub struct ActivityRepo;

impl ActivityRepo {
    /// Captures a 5-minute online presence sample, prunes stale rows, updates simultaneous peaks,
    /// refreshes current month's online peak/avg, and records sampler health.
    pub async fn record_sample(
        pool: &PgPool,
        track_guests: bool,
    ) -> Result<OnlineSamplePoint, DbError> {
        let _ = PresenceRepo::prune_stale(pool, ONLINE_WINDOW_MINUTES).await?;
        let (members_online, hidden_online, spiders_raw, guests_raw) =
            PresenceRepo::count_live_buckets(pool, ONLINE_WINDOW_MINUTES).await?;

        let (spiders_online, guests_online) = if track_guests {
            (spiders_raw, guests_raw)
        } else {
            (0, 0)
        };

        PresenceRepo::update_peaks_from_counts(
            pool,
            members_online,
            spiders_online + guests_online,
        )
        .await?;

        let now = Utc::now();
        sqlx::query(
            "INSERT INTO plg_activity_samples (
                sampled_at, members_online, hidden_online, guests_online, spiders_online
             )
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (sampled_at) DO UPDATE SET
                members_online = EXCLUDED.members_online,
                hidden_online = EXCLUDED.hidden_online,
                guests_online = EXCLUDED.guests_online,
                spiders_online = EXCLUDED.spiders_online",
        )
        .bind(now)
        .bind(members_online)
        .bind(hidden_online)
        .bind(guests_online)
        .bind(spiders_online)
        .execute(pool)
        .await?;

        // Update current month's forum-wide peak & avg online members from samples.
        let current_ym = now.format("%Y-%m").to_string();
        sqlx::query(
            "INSERT INTO plg_activity_monthly (
                year_month, board_id, posts_count, topics_count, active_users_count,
                new_users_count, peak_members_online, avg_members_online, is_frozen
             )
             SELECT
                $1,
                0::bigint,
                0, 0, 0, 0,
                COALESCE(MAX(members_online), 0)::int,
                COALESCE(AVG(members_online), 0)::real,
                FALSE
             FROM plg_activity_samples
             WHERE to_char(sampled_at AT TIME ZONE 'UTC', 'YYYY-MM') = $1
             ON CONFLICT (year_month, board_id) DO UPDATE SET
                peak_members_online = GREATEST(plg_activity_monthly.peak_members_online, EXCLUDED.peak_members_online),
                avg_members_online  = EXCLUDED.avg_members_online,
                is_frozen           = FALSE",
        )
        .bind(&current_ym)
        .execute(pool)
        .await?;

        // Retain at most 90 days of high-resolution 5-minute samples.
        let _ = sqlx::query(
            "DELETE FROM plg_activity_samples WHERE sampled_at < NOW() - INTERVAL '90 days'",
        )
        .execute(pool)
        .await;

        let _ = sqlx::query(
            "INSERT INTO plg_kv_store (plugin_id, namespace, key, value, updated_at)
             VALUES ('activity', 'health', 'last_sample', to_jsonb($1::text), NOW())
             ON CONFLICT (plugin_id, namespace, key) DO UPDATE SET
                value = EXCLUDED.value,
                updated_at = NOW()",
        )
        .bind(now.to_rfc3339())
        .execute(pool)
        .await;

        Ok(OnlineSamplePoint {
            sampled_at: now,
            members_online,
            hidden_online,
            guests_online,
            spiders_online,
        })
    }

    /// Aggregates ground-truth daily post, topic, author, and signup counts for the past `days_back`.
    pub async fn rollup_daily(pool: &PgPool, days_back: i32) -> Result<u64, DbError> {
        let lookback = days_back.clamp(1, 3650);

        // 1. Per-board daily rollup (board_id > 0)
        let r1 = sqlx::query(
            "WITH post_agg AS (
                SELECT (created_at AT TIME ZONE 'UTC')::date AS day,
                       board_id,
                       COUNT(*)::int AS p_cnt,
                       COUNT(DISTINCT author_id)::int AS u_cnt
                FROM posts
                WHERE deleted_at IS NULL
                  AND is_approved = TRUE
                  AND created_at >= (CURRENT_DATE - make_interval(days => $1))
                GROUP BY 1, 2
             ),
             topic_agg AS (
                SELECT (created_at AT TIME ZONE 'UTC')::date AS day,
                       board_id,
                       COUNT(*)::int AS t_cnt
                FROM topics
                WHERE deleted_at IS NULL
                  AND is_approved = TRUE
                  AND created_at >= (CURRENT_DATE - make_interval(days => $1))
                GROUP BY 1, 2
             )
             INSERT INTO plg_activity_daily (day, board_id, posts_count, topics_count, active_users_count, new_users_count)
             SELECT
                COALESCE(p.day, t.day) AS day,
                COALESCE(p.board_id, t.board_id) AS board_id,
                COALESCE(p.p_cnt, 0),
                COALESCE(t.t_cnt, 0),
                COALESCE(p.u_cnt, 0),
                0
             FROM post_agg p
             FULL OUTER JOIN topic_agg t ON t.day = p.day AND t.board_id = p.board_id
             ON CONFLICT (day, board_id) DO UPDATE SET
                posts_count = EXCLUDED.posts_count,
                topics_count = EXCLUDED.topics_count,
                active_users_count = EXCLUDED.active_users_count",
        )
        .bind(lookback)
        .execute(pool)
        .await?
        .rows_affected();

        // 2. Forum-wide aggregate row (board_id = 0)
        let r2 = sqlx::query(
            "WITH post_agg AS (
                SELECT (created_at AT TIME ZONE 'UTC')::date AS day,
                       COUNT(*)::int AS p_cnt,
                       COUNT(DISTINCT author_id)::int AS u_cnt
                FROM posts
                WHERE deleted_at IS NULL
                  AND is_approved = TRUE
                  AND created_at >= (CURRENT_DATE - make_interval(days => $1))
                GROUP BY 1
             ),
             topic_agg AS (
                SELECT (created_at AT TIME ZONE 'UTC')::date AS day,
                       COUNT(*)::int AS t_cnt
                FROM topics
                WHERE deleted_at IS NULL
                  AND is_approved = TRUE
                  AND created_at >= (CURRENT_DATE - make_interval(days => $1))
                GROUP BY 1
             ),
             user_agg AS (
                SELECT (created_at AT TIME ZONE 'UTC')::date AS day,
                       COUNT(*)::int AS nu_cnt
                FROM users
                WHERE is_bot = FALSE
                  AND created_at >= (CURRENT_DATE - make_interval(days => $1))
                GROUP BY 1
             ),
             days AS (
                SELECT day FROM post_agg
                UNION
                SELECT day FROM topic_agg
                UNION
                SELECT day FROM user_agg
             )
             INSERT INTO plg_activity_daily (day, board_id, posts_count, topics_count, active_users_count, new_users_count)
             SELECT
                d.day,
                0::bigint,
                COALESCE(p.p_cnt, 0),
                COALESCE(t.t_cnt, 0),
                COALESCE(p.u_cnt, 0),
                COALESCE(u.nu_cnt, 0)
             FROM days d
             LEFT JOIN post_agg p ON p.day = d.day
             LEFT JOIN topic_agg t ON t.day = d.day
             LEFT JOIN user_agg u ON u.day = d.day
             ON CONFLICT (day, board_id) DO UPDATE SET
                posts_count = EXCLUDED.posts_count,
                topics_count = EXCLUDED.topics_count,
                active_users_count = EXCLUDED.active_users_count,
                new_users_count = EXCLUDED.new_users_count",
        )
        .bind(lookback)
        .execute(pool)
        .await?
        .rows_affected();

        Ok(r1 + r2)
    }

    /// Rebuilds all-time monthly history (freezing completed past months), per-board monthly
    /// aggregates, the 7x24 posting rhythm heatmap, and recent 30-day daily rollups.
    pub async fn rebuild_all_history(pool: &PgPool) -> Result<HistoryRebuildSummary, DbError> {
        let current_ym = Utc::now().format("%Y-%m").to_string();

        // 1. Per-board all-time monthly history
        let monthly_board_rows = sqlx::query(
            "WITH post_agg AS (
                SELECT to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM') AS ym,
                       board_id,
                       COUNT(*)::int AS p_cnt,
                       COUNT(DISTINCT author_id)::int AS u_cnt
                FROM posts
                WHERE deleted_at IS NULL AND is_approved = TRUE
                GROUP BY 1, 2
             ),
             topic_agg AS (
                SELECT to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM') AS ym,
                       board_id,
                       COUNT(*)::int AS t_cnt
                FROM topics
                WHERE deleted_at IS NULL AND is_approved = TRUE
                GROUP BY 1, 2
             )
             INSERT INTO plg_activity_monthly (
                year_month, board_id, posts_count, topics_count, active_users_count,
                new_users_count, peak_members_online, avg_members_online, is_frozen
             )
             SELECT
                COALESCE(p.ym, t.ym) AS ym,
                COALESCE(p.board_id, t.board_id) AS board_id,
                COALESCE(p.p_cnt, 0),
                COALESCE(t.t_cnt, 0),
                COALESCE(p.u_cnt, 0),
                0,
                0,
                0.0,
                (COALESCE(p.ym, t.ym) < $1)
             FROM post_agg p
             FULL OUTER JOIN topic_agg t ON t.ym = p.ym AND t.board_id = p.board_id
             ON CONFLICT (year_month, board_id) DO UPDATE SET
                posts_count = EXCLUDED.posts_count,
                topics_count = EXCLUDED.topics_count,
                active_users_count = EXCLUDED.active_users_count,
                is_frozen = EXCLUDED.is_frozen",
        )
        .bind(&current_ym)
        .execute(pool)
        .await?
        .rows_affected();

        // 2. Forum-wide all-time monthly history (board_id = 0)
        let monthly_forum_rows = sqlx::query(
            "WITH post_agg AS (
                SELECT to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM') AS ym,
                       COUNT(*)::int AS p_cnt,
                       COUNT(DISTINCT author_id)::int AS u_cnt
                FROM posts
                WHERE deleted_at IS NULL AND is_approved = TRUE
                GROUP BY 1
             ),
             topic_agg AS (
                SELECT to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM') AS ym,
                       COUNT(*)::int AS t_cnt
                FROM topics
                WHERE deleted_at IS NULL AND is_approved = TRUE
                GROUP BY 1
             ),
             user_agg AS (
                SELECT to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM') AS ym,
                       COUNT(*)::int AS nu_cnt
                FROM users
                WHERE is_bot = FALSE
                GROUP BY 1
             ),
             sample_agg AS (
                SELECT to_char(sampled_at AT TIME ZONE 'UTC', 'YYYY-MM') AS ym,
                       COALESCE(MAX(members_online), 0)::int AS peak_m,
                       COALESCE(AVG(members_online), 0)::real AS avg_m
                FROM plg_activity_samples
                GROUP BY 1
             ),
             months AS (
                SELECT ym FROM post_agg
                UNION
                SELECT ym FROM topic_agg
                UNION
                SELECT ym FROM user_agg
                UNION
                SELECT ym FROM sample_agg
             )
             INSERT INTO plg_activity_monthly (
                year_month, board_id, posts_count, topics_count, active_users_count,
                new_users_count, peak_members_online, avg_members_online, is_frozen
             )
             SELECT
                m.ym,
                0::bigint,
                COALESCE(p.p_cnt, 0),
                COALESCE(t.t_cnt, 0),
                COALESCE(p.u_cnt, 0),
                COALESCE(u.nu_cnt, 0),
                COALESCE(s.peak_m, 0),
                COALESCE(s.avg_m, 0.0),
                (m.ym < $1)
             FROM months m
             LEFT JOIN post_agg p ON p.ym = m.ym
             LEFT JOIN topic_agg t ON t.ym = m.ym
             LEFT JOIN user_agg u ON u.ym = m.ym
             LEFT JOIN sample_agg s ON s.ym = m.ym
             ON CONFLICT (year_month, board_id) DO UPDATE SET
                posts_count = EXCLUDED.posts_count,
                topics_count = EXCLUDED.topics_count,
                active_users_count = EXCLUDED.active_users_count,
                new_users_count = EXCLUDED.new_users_count,
                peak_members_online = GREATEST(plg_activity_monthly.peak_members_online, EXCLUDED.peak_members_online),
                avg_members_online = CASE
                    WHEN EXCLUDED.avg_members_online > 0 THEN EXCLUDED.avg_members_online
                    ELSE plg_activity_monthly.avg_members_online
                END,
                is_frozen = EXCLUDED.is_frozen",
        )
        .bind(&current_ym)
        .execute(pool)
        .await?
        .rows_affected();

        // 3. Rebuild 7x24 posting rhythm heatmap (per-board + forum-wide)
        let heatmap_rows = Self::rebuild_heatmap(pool).await?;

        // 4. Refresh recent daily rollups
        let daily_rows = Self::rollup_daily(pool, 30).await?;

        Ok(HistoryRebuildSummary {
            monthly_forum_rows,
            monthly_board_rows,
            heatmap_rows,
            daily_rows,
        })
    }

    /// Recomputes the 7x24 posting heatmap across all approved, non-deleted posts.
    pub async fn rebuild_heatmap(pool: &PgPool) -> Result<u64, DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("DELETE FROM plg_activity_heatmap")
            .execute(&mut *tx)
            .await?;

        let r1 = sqlx::query(
            "INSERT INTO plg_activity_heatmap (board_id, day_of_week, hour_utc, posts_count)
             SELECT board_id,
                    EXTRACT(DOW FROM created_at AT TIME ZONE 'UTC')::smallint,
                    EXTRACT(HOUR FROM created_at AT TIME ZONE 'UTC')::smallint,
                    COUNT(*)::int
             FROM posts
             WHERE deleted_at IS NULL AND is_approved = TRUE
             GROUP BY 1, 2, 3",
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();

        let r2 = sqlx::query(
            "INSERT INTO plg_activity_heatmap (board_id, day_of_week, hour_utc, posts_count)
             SELECT 0::bigint,
                    EXTRACT(DOW FROM created_at AT TIME ZONE 'UTC')::smallint,
                    EXTRACT(HOUR FROM created_at AT TIME ZONE 'UTC')::smallint,
                    COUNT(*)::int
             FROM posts
             WHERE deleted_at IS NULL AND is_approved = TRUE
             GROUP BY 2, 3",
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();

        tx.commit().await?;
        Ok(r1 + r2)
    }

    /// Incrementally refreshes only the live current UTC month (preserving all frozen past months)
    /// and freezes any prior month that rolled over since the last refresh.
    pub async fn refresh_current_month(pool: &PgPool) -> Result<u64, DbError> {
        let current_ym = Utc::now().format("%Y-%m").to_string();

        // Freeze any earlier live months automatically on month rollover.
        let _ = sqlx::query(
            "UPDATE plg_activity_monthly
             SET is_frozen = TRUE
             WHERE is_frozen = FALSE AND year_month < $1",
        )
        .bind(&current_ym)
        .execute(pool)
        .await?;

        let r1 = sqlx::query(
            "WITH post_agg AS (
                SELECT board_id,
                       COUNT(*)::int AS p_cnt,
                       COUNT(DISTINCT author_id)::int AS u_cnt
                FROM posts
                WHERE deleted_at IS NULL
                  AND is_approved = TRUE
                  AND to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM') = $1
                GROUP BY 1
             ),
             topic_agg AS (
                SELECT board_id,
                       COUNT(*)::int AS t_cnt
                FROM topics
                WHERE deleted_at IS NULL
                  AND is_approved = TRUE
                  AND to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM') = $1
                GROUP BY 1
             )
             INSERT INTO plg_activity_monthly (
                year_month, board_id, posts_count, topics_count, active_users_count,
                new_users_count, peak_members_online, avg_members_online, is_frozen
             )
             SELECT
                $1,
                COALESCE(p.board_id, t.board_id),
                COALESCE(p.p_cnt, 0),
                COALESCE(t.t_cnt, 0),
                COALESCE(p.u_cnt, 0),
                0, 0, 0.0, FALSE
             FROM post_agg p
             FULL OUTER JOIN topic_agg t ON t.board_id = p.board_id
             ON CONFLICT (year_month, board_id) DO UPDATE SET
                posts_count = EXCLUDED.posts_count,
                topics_count = EXCLUDED.topics_count,
                active_users_count = EXCLUDED.active_users_count,
                is_frozen = FALSE",
        )
        .bind(&current_ym)
        .execute(pool)
        .await?
        .rows_affected();

        let r2 = sqlx::query(
            "WITH post_agg AS (
                SELECT COUNT(*)::int AS p_cnt,
                       COUNT(DISTINCT author_id)::int AS u_cnt
                FROM posts
                WHERE deleted_at IS NULL
                  AND is_approved = TRUE
                  AND to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM') = $1
             ),
             topic_agg AS (
                SELECT COUNT(*)::int AS t_cnt
                FROM topics
                WHERE deleted_at IS NULL
                  AND is_approved = TRUE
                  AND to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM') = $1
             ),
             user_agg AS (
                SELECT COUNT(*)::int AS nu_cnt
                FROM users
                WHERE is_bot = FALSE
                  AND to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM') = $1
             ),
             sample_agg AS (
                SELECT COALESCE(MAX(members_online), 0)::int AS peak_m,
                       COALESCE(AVG(members_online), 0)::real AS avg_m
                FROM plg_activity_samples
                WHERE to_char(sampled_at AT TIME ZONE 'UTC', 'YYYY-MM') = $1
             )
             INSERT INTO plg_activity_monthly (
                year_month, board_id, posts_count, topics_count, active_users_count,
                new_users_count, peak_members_online, avg_members_online, is_frozen
             )
             SELECT
                $1,
                0::bigint,
                p.p_cnt,
                t.t_cnt,
                p.u_cnt,
                u.nu_cnt,
                s.peak_m,
                s.avg_m,
                FALSE
             FROM post_agg p, topic_agg t, user_agg u, sample_agg s
             WHERE p.p_cnt > 0 OR t.t_cnt > 0 OR u.nu_cnt > 0 OR s.peak_m > 0
             ON CONFLICT (year_month, board_id) DO UPDATE SET
                posts_count = EXCLUDED.posts_count,
                topics_count = EXCLUDED.topics_count,
                active_users_count = EXCLUDED.active_users_count,
                new_users_count = EXCLUDED.new_users_count,
                peak_members_online = GREATEST(plg_activity_monthly.peak_members_online, EXCLUDED.peak_members_online),
                avg_members_online = CASE
                    WHEN EXCLUDED.avg_members_online > 0 THEN EXCLUDED.avg_members_online
                    ELSE plg_activity_monthly.avg_members_online
                END,
                is_frozen = FALSE",
        )
        .bind(&current_ym)
        .execute(pool)
        .await?
        .rows_affected();

        Ok(r1 + r2)
    }

    /// Runs a full historical backfill if `plg_activity_monthly` is empty, otherwise refreshes
    /// only the current month + recent daily rollups.
    pub async fn ensure_history_backfilled(pool: &PgPool) -> Result<(), DbError> {
        let has_rows: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM plg_activity_monthly)")
                .fetch_one(pool)
                .await?;
        if !has_rows {
            let _ = Self::rebuild_all_history(pool).await?;
        } else {
            let _ = Self::rollup_daily(pool, 30).await?;
            let _ = Self::refresh_current_month(pool).await?;
        }
        Ok(())
    }

    /// Loads sampler health and index coverage diagnostics for Admin / Activity Overview.
    pub async fn load_sampler_health(pool: &PgPool) -> Result<SamplerHealth, DbError> {
        let (last_sampled_at, total_samples): (Option<DateTime<Utc>>, i64) =
            sqlx::query_as("SELECT MAX(sampled_at), COUNT(*)::bigint FROM plg_activity_samples")
                .fetch_one(pool)
                .await?;

        let (months_indexed, board_months_indexed): (i64, i64) = sqlx::query_as(
            "SELECT
                COUNT(*) FILTER (WHERE board_id = 0)::bigint,
                COUNT(*) FILTER (WHERE board_id > 0)::bigint
             FROM plg_activity_monthly",
        )
        .fetch_one(pool)
        .await?;

        Ok(SamplerHealth {
            last_sampled_at,
            total_samples,
            months_indexed,
            board_months_indexed,
        })
    }

    /// Loads recent 5-minute online presence samples for the Overview online trend chart.
    pub async fn load_online_samples(
        pool: &PgPool,
        hours_back: i32,
    ) -> Result<Vec<OnlineSamplePoint>, DbError> {
        let hrs = hours_back.clamp(1, 24 * 30);
        let rows: Vec<OnlineSamplePoint> = sqlx::query_as(
            "SELECT sampled_at, members_online, hidden_online, guests_online, spiders_online
             FROM plg_activity_samples
             WHERE sampled_at >= NOW() - make_interval(hours => $1)
             ORDER BY sampled_at ASC
             LIMIT 1000",
        )
        .bind(hrs)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Loads RBAC-filtered top posters (excluding bots) over the given lookback or all time.
    pub async fn load_top_posters(
        pool: &PgPool,
        allowed_board_ids: &[i64],
        days_opt: Option<i32>,
        limit: i64,
    ) -> Result<Vec<TopPosterEntry>, DbError> {
        if allowed_board_ids.is_empty() {
            return Ok(Vec::new());
        }
        let lim = limit.clamp(1, 50);
        let rows: Vec<TopPosterEntry> = if let Some(days) = days_opt {
            let d = days.clamp(1, 3650);
            sqlx::query_as(
                "SELECT u.id AS user_id, u.username, u.display_name,
                        COUNT(p.id)::bigint AS posts_count,
                        COUNT(DISTINCT CASE WHEN t.first_post_id = p.id THEN t.id END)::bigint AS topics_count
                 FROM posts p
                 JOIN users u ON u.id = p.author_id
                 LEFT JOIN topics t ON t.id = p.topic_id
                 WHERE p.board_id = ANY($1)
                   AND p.deleted_at IS NULL
                   AND p.is_approved = TRUE
                   AND u.is_bot = FALSE
                   AND p.created_at >= NOW() - make_interval(days => $2)
                 GROUP BY u.id, u.username, u.display_name
                 ORDER BY posts_count DESC, u.id ASC
                 LIMIT $3",
            )
            .bind(allowed_board_ids)
            .bind(d)
            .bind(lim)
            .fetch_all(pool)
            .await?
        } else {
            sqlx::query_as(
                "SELECT u.id AS user_id, u.username, u.display_name,
                        COUNT(p.id)::bigint AS posts_count,
                        COUNT(DISTINCT CASE WHEN t.first_post_id = p.id THEN t.id END)::bigint AS topics_count
                 FROM posts p
                 JOIN users u ON u.id = p.author_id
                 LEFT JOIN topics t ON t.id = p.topic_id
                 WHERE p.board_id = ANY($1)
                   AND p.deleted_at IS NULL
                   AND p.is_approved = TRUE
                   AND u.is_bot = FALSE
                 GROUP BY u.id, u.username, u.display_name
                 ORDER BY posts_count DESC, u.id ASC
                 LIMIT $2",
            )
            .bind(allowed_board_ids)
            .bind(lim)
            .fetch_all(pool)
            .await?
        };
        Ok(rows)
    }

    /// Loads RBAC-filtered activity metrics restricted strictly to `allowed_board_ids`.
    pub async fn load_panel_summary(
        pool: &PgPool,
        allowed_board_ids: &[i64],
        days: i32,
    ) -> Result<ActivityPanelSummary, DbError> {
        let days = days.clamp(1, 365);
        if allowed_board_ids.is_empty() {
            return Ok(ActivityPanelSummary {
                days,
                total_posts: 0,
                total_topics: 0,
                avg_active_users: 0,
                total_new_users: 0,
                sparkline_svg: render_sparkline_svg(&[]),
                daily: Vec::new(),
                top_boards: Vec::new(),
            });
        }

        let daily: Vec<DailyActivityPoint> = sqlx::query_as(
            "SELECT
                d.day,
                COALESCE(SUM(d.posts_count), 0)::int AS posts_count,
                COALESCE(SUM(d.topics_count), 0)::int AS topics_count,
                LEAST(
                    COALESCE(SUM(d.active_users_count), 0)::int,
                    COALESCE(MAX(f.active_users_count), COALESCE(SUM(d.active_users_count), 0))::int
                ) AS active_users_count,
                COALESCE(MAX(f.new_users_count), 0)::int AS new_users_count
             FROM plg_activity_daily d
             LEFT JOIN plg_activity_daily f ON f.day = d.day AND f.board_id = 0
             WHERE d.board_id = ANY($1)
               AND d.day >= (CURRENT_DATE - make_interval(days => $2))::date
             GROUP BY d.day
             ORDER BY d.day ASC",
        )
        .bind(allowed_board_ids)
        .bind(days)
        .fetch_all(pool)
        .await?;

        let top_rows: Vec<(i64, String, String, i64, i64)> = sqlx::query_as(
            "SELECT b.id, b.name, b.slug,
                    COALESCE(SUM(d.posts_count), 0)::bigint AS posts_count,
                    COALESCE(SUM(d.topics_count), 0)::bigint AS topics_count
             FROM plg_activity_daily d
             JOIN boards b ON b.id = d.board_id
             WHERE d.board_id = ANY($1)
               AND d.day >= (CURRENT_DATE - make_interval(days => $2))::date
             GROUP BY b.id, b.name, b.slug
             HAVING COALESCE(SUM(d.posts_count), 0) > 0
             ORDER BY posts_count DESC, b.id ASC
             LIMIT 10",
        )
        .bind(allowed_board_ids)
        .bind(days)
        .fetch_all(pool)
        .await?;

        let total_posts: i64 = daily.iter().map(|d| i64::from(d.posts_count)).sum();
        let total_topics: i64 = daily.iter().map(|d| i64::from(d.topics_count)).sum();
        let total_new_users: i64 = daily.iter().map(|d| i64::from(d.new_users_count)).sum();
        let avg_active_users = if daily.is_empty() {
            0
        } else {
            daily
                .iter()
                .map(|d| i64::from(d.active_users_count))
                .sum::<i64>()
                / i64::try_from(daily.len()).unwrap_or(1)
        };

        let values: Vec<i32> = daily.iter().map(|d| d.posts_count).collect();
        let sparkline_svg = render_sparkline_svg(&values);

        let top_boards = top_rows
            .into_iter()
            .map(
                |(board_id, name, slug, posts_count, topics_count)| BoardActivitySummary {
                    board_id,
                    name,
                    slug,
                    posts_count,
                    topics_count,
                },
            )
            .collect();

        Ok(ActivityPanelSummary {
            days,
            total_posts,
            total_topics,
            avg_active_users,
            total_new_users,
            sparkline_svg,
            daily,
            top_boards,
        })
    }

    /// Loads RBAC-filtered all-time monthly history with optional year filter.
    pub async fn load_monthly_history(
        pool: &PgPool,
        allowed_board_ids: &[i64],
        selected_year: Option<i32>,
    ) -> Result<MonthlyHistorySummary, DbError> {
        if allowed_board_ids.is_empty() {
            return Ok(MonthlyHistorySummary {
                months: Vec::new(),
                available_years: Vec::new(),
                selected_year,
                total_posts: 0,
                total_topics: 0,
                total_new_users: 0,
                frozen_months_count: 0,
                chart_svg: render_wide_bar_svg(&[], "Monthly posting history"),
            });
        }

        let years_raw: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT LEFT(year_month, 4) AS yr
             FROM plg_activity_monthly
             WHERE board_id = ANY($1)
             ORDER BY yr DESC",
        )
        .bind(allowed_board_ids)
        .fetch_all(pool)
        .await?;
        let available_years: Vec<i32> = years_raw
            .into_iter()
            .filter_map(|y| y.parse::<i32>().ok())
            .collect();

        let year_prefix = selected_year.map(|y| format!("{y:04}-%"));
        let months_asc: Vec<MonthlyActivityRow> = if let Some(ref pat) = year_prefix {
            sqlx::query_as(
                "SELECT
                    m.year_month,
                    COALESCE(SUM(m.posts_count), 0)::int AS posts_count,
                    COALESCE(SUM(m.topics_count), 0)::int AS topics_count,
                    LEAST(
                        COALESCE(SUM(m.active_users_count), 0)::int,
                        COALESCE(MAX(f.active_users_count), COALESCE(SUM(m.active_users_count), 0))::int
                    ) AS active_users_count,
                    COALESCE(MAX(f.new_users_count), 0)::int AS new_users_count,
                    COALESCE(MAX(f.peak_members_online), 0)::int AS peak_members_online,
                    COALESCE(MAX(f.avg_members_online), 0.0)::real AS avg_members_online,
                    BOOL_AND(m.is_frozen) AS is_frozen
                 FROM plg_activity_monthly m
                 LEFT JOIN plg_activity_monthly f ON f.year_month = m.year_month AND f.board_id = 0
                 WHERE m.board_id = ANY($1)
                   AND m.year_month LIKE $2
                 GROUP BY m.year_month
                 ORDER BY m.year_month ASC",
            )
            .bind(allowed_board_ids)
            .bind(pat)
            .fetch_all(pool)
            .await?
        } else {
            sqlx::query_as(
                "SELECT
                    m.year_month,
                    COALESCE(SUM(m.posts_count), 0)::int AS posts_count,
                    COALESCE(SUM(m.topics_count), 0)::int AS topics_count,
                    LEAST(
                        COALESCE(SUM(m.active_users_count), 0)::int,
                        COALESCE(MAX(f.active_users_count), COALESCE(SUM(m.active_users_count), 0))::int
                    ) AS active_users_count,
                    COALESCE(MAX(f.new_users_count), 0)::int AS new_users_count,
                    COALESCE(MAX(f.peak_members_online), 0)::int AS peak_members_online,
                    COALESCE(MAX(f.avg_members_online), 0.0)::real AS avg_members_online,
                    BOOL_AND(m.is_frozen) AS is_frozen
                 FROM plg_activity_monthly m
                 LEFT JOIN plg_activity_monthly f ON f.year_month = m.year_month AND f.board_id = 0
                 WHERE m.board_id = ANY($1)
                 GROUP BY m.year_month
                 ORDER BY m.year_month ASC",
            )
            .bind(allowed_board_ids)
            .fetch_all(pool)
            .await?
        };

        let chart_vals: Vec<(String, i32)> = months_asc
            .iter()
            .map(|m| (m.year_month.clone(), m.posts_count))
            .collect();
        let chart_svg = render_wide_bar_svg(&chart_vals, "Monthly posting history");

        let total_posts: i64 = months_asc.iter().map(|m| i64::from(m.posts_count)).sum();
        let total_topics: i64 = months_asc.iter().map(|m| i64::from(m.topics_count)).sum();
        let total_new_users: i64 = months_asc
            .iter()
            .map(|m| i64::from(m.new_users_count))
            .sum();
        let frozen_months_count = months_asc.iter().filter(|m| m.is_frozen).count();

        let mut months_desc = months_asc;
        months_desc.reverse();

        Ok(MonthlyHistorySummary {
            months: months_desc,
            available_years,
            selected_year,
            total_posts,
            total_topics,
            total_new_users,
            frozen_months_count,
            chart_svg,
        })
    }

    /// Loads RBAC-filtered per-board posting breakdown over `days_opt` (or all time when `None`).
    pub async fn load_boards_breakdown(
        pool: &PgPool,
        allowed_board_ids: &[i64],
        days_opt: Option<i32>,
    ) -> Result<Vec<BoardBreakdownRow>, DbError> {
        if allowed_board_ids.is_empty() {
            return Ok(Vec::new());
        }

        let rows: Vec<(i64, String, String, i64, i64, i64)> = if let Some(days) = days_opt {
            let d = days.clamp(1, 3650);
            sqlx::query_as(
                "SELECT b.id, b.name, b.slug,
                        COALESCE(SUM(a.posts_count), 0)::bigint AS posts_count,
                        COALESCE(SUM(a.topics_count), 0)::bigint AS topics_count,
                        COALESCE(MAX(a.active_users_count), 0)::bigint AS active_users_count
                 FROM boards b
                 LEFT JOIN plg_activity_daily a
                   ON a.board_id = b.id
                  AND a.day >= (CURRENT_DATE - make_interval(days => $2))::date
                 WHERE b.id = ANY($1)
                 GROUP BY b.id, b.name, b.slug
                 ORDER BY posts_count DESC, b.id ASC",
            )
            .bind(allowed_board_ids)
            .bind(d)
            .fetch_all(pool)
            .await?
        } else {
            sqlx::query_as(
                "SELECT b.id, b.name, b.slug,
                        COALESCE(SUM(m.posts_count), 0)::bigint AS posts_count,
                        COALESCE(SUM(m.topics_count), 0)::bigint AS topics_count,
                        COALESCE(MAX(m.active_users_count), 0)::bigint AS active_users_count
                 FROM boards b
                 LEFT JOIN plg_activity_monthly m ON m.board_id = b.id
                 WHERE b.id = ANY($1)
                 GROUP BY b.id, b.name, b.slug
                 ORDER BY posts_count DESC, b.id ASC",
            )
            .bind(allowed_board_ids)
            .fetch_all(pool)
            .await?
        };

        let grand_total: i64 = rows.iter().map(|r| r.3).sum();
        let out = rows
            .into_iter()
            .map(
                |(board_id, name, slug, posts_count, topics_count, active_users_count)| {
                    let share_pct = if grand_total > 0 {
                        ((posts_count as f64) * 100.0 / (grand_total as f64) * 10.0).round() / 10.0
                    } else {
                        0.0
                    };
                    BoardBreakdownRow {
                        board_id,
                        name,
                        slug,
                        posts_count,
                        topics_count,
                        active_users_count,
                        share_pct,
                    }
                },
            )
            .collect();

        Ok(out)
    }

    /// Loads a single board's all-time monthly history and top posters.
    /// Callers MUST verify `board.view` permission before calling this method!
    pub async fn load_board_monthly_history(
        pool: &PgPool,
        board_id: i64,
    ) -> Result<Option<BoardMonthlyDetail>, DbError> {
        let board_meta: Option<(i64, String, String)> =
            sqlx::query_as("SELECT id, name, slug FROM boards WHERE id = $1")
                .bind(board_id)
                .fetch_optional(pool)
                .await?;
        let Some((bid, board_name, board_slug)) = board_meta else {
            return Ok(None);
        };

        let months_asc: Vec<MonthlyActivityRow> = sqlx::query_as(
            "SELECT year_month, posts_count, topics_count, active_users_count,
                    new_users_count, peak_members_online, avg_members_online, is_frozen
             FROM plg_activity_monthly
             WHERE board_id = $1
             ORDER BY year_month ASC",
        )
        .bind(bid)
        .fetch_all(pool)
        .await?;

        let total_posts: i64 = months_asc.iter().map(|m| i64::from(m.posts_count)).sum();
        let total_topics: i64 = months_asc.iter().map(|m| i64::from(m.topics_count)).sum();

        let (peak_month, peak_month_posts) = months_asc
            .iter()
            .max_by_key(|m| m.posts_count)
            .map_or((None, 0), |m| (Some(m.year_month.clone()), m.posts_count));

        let chart_vals: Vec<(String, i32)> = months_asc
            .iter()
            .map(|m| (m.year_month.clone(), m.posts_count))
            .collect();
        let chart_svg = render_wide_bar_svg(&chart_vals, "Board monthly posting history");

        let top_posters = Self::load_top_posters(pool, &[bid], None, 15).await?;

        let mut months_desc = months_asc;
        months_desc.reverse();

        Ok(Some(BoardMonthlyDetail {
            board_id: bid,
            board_name,
            board_slug,
            months: months_desc,
            total_posts,
            total_topics,
            peak_month,
            peak_month_posts,
            top_posters,
            chart_svg,
        }))
    }

    /// Loads the RBAC-filtered 7x24 posting rhythm heatmap (Day of Week x Hour UTC).
    pub async fn load_rhythm_heatmap(
        pool: &PgPool,
        allowed_board_ids: &[i64],
    ) -> Result<RhythmHeatmap, DbError> {
        const DAY_LABELS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        let mut grid = [[0i64; 24]; 7];

        if !allowed_board_ids.is_empty() {
            let rows: Vec<(i16, i16, i64)> = sqlx::query_as(
                "SELECT day_of_week, hour_utc, COALESCE(SUM(posts_count), 0)::bigint
                 FROM plg_activity_heatmap
                 WHERE board_id = ANY($1)
                 GROUP BY day_of_week, hour_utc",
            )
            .bind(allowed_board_ids)
            .fetch_all(pool)
            .await?;

            for (dow, hr, cnt) in rows {
                if (0..7).contains(&dow) && (0..24).contains(&hr) {
                    grid[dow as usize][hr as usize] = cnt.max(0);
                }
            }
        }

        let mut max_cell = 0i64;
        let mut total_posts = 0i64;
        let mut day_totals = [0i64; 7];
        let mut hour_totals = vec![0i64; 24];

        for d in 0..7 {
            for h in 0..24 {
                let c = grid[d][h];
                total_posts += c;
                day_totals[d] += c;
                hour_totals[h] += c;
                if c > max_cell {
                    max_cell = c;
                }
            }
        }

        // Present Monday -> Sunday order for readability while matching PostgreSQL DOW (0=Sun..6=Sat).
        let display_order: [usize; 7] = [1, 2, 3, 4, 5, 6, 0];
        let mut rows = Vec::with_capacity(7);
        for d in display_order {
            let mut cells = Vec::with_capacity(24);
            for (h, &count) in grid[d].iter().enumerate() {
                let level = heatmap_level(count, max_cell);
                cells.push(HeatmapCell {
                    hour_utc: i16::try_from(h).unwrap_or(0),
                    posts_count: count,
                    level,
                });
            }
            rows.push(HeatmapDayRow {
                day_index: i16::try_from(d).unwrap_or(0),
                day_label: DAY_LABELS[d],
                total_posts: day_totals[d],
                cells,
            });
        }

        let peak_day_idx = (0..7).max_by_key(|&d| day_totals[d]).unwrap_or(0);
        let peak_hour_idx = (0..24).max_by_key(|&h| hour_totals[h]).unwrap_or(0);
        let quiet_hour_idx = (0..24).min_by_key(|&h| hour_totals[h]).unwrap_or(0);

        Ok(RhythmHeatmap {
            rows,
            hour_totals,
            total_posts,
            max_cell_posts: max_cell,
            peak_day_label: if total_posts > 0 {
                DAY_LABELS[peak_day_idx].to_string()
            } else {
                "-".to_string()
            },
            peak_hour_label: if total_posts > 0 {
                format!("{peak_hour_idx:02}:00 UTC")
            } else {
                "-".to_string()
            },
            quietest_hour_label: if total_posts > 0 {
                format!("{quiet_hour_idx:02}:00 UTC")
            } else {
                "-".to_string()
            },
        })
    }

    /// Exports an admin-only RFC-4180 UTF-8 CSV for the requested dataset.
    pub async fn export_csv(
        pool: &PgPool,
        allowed_board_ids: &[i64],
        dataset: &str,
        show_registers: bool,
    ) -> Result<(String, String), DbError> {
        let mut out = String::from("\u{feff}"); // UTF-8 BOM for clean spreadsheet import
        let filename = match dataset {
            "history" => {
                let hist = Self::load_monthly_history(pool, allowed_board_ids, None).await?;
                if show_registers {
                    out.push_str("month,posts,topics,active_authors,new_members,peak_members_online,avg_members_online,status\r\n");
                } else {
                    out.push_str("month,posts,topics,active_authors,peak_members_online,avg_members_online,status\r\n");
                }
                for m in hist.months {
                    let status = if m.is_frozen { "frozen" } else { "live" };
                    if show_registers {
                        let _ = write!(
                            out,
                            "{},{},{},{},{},{},{:.1},{}\r\n",
                            csv_cell(&m.year_month),
                            m.posts_count,
                            m.topics_count,
                            m.active_users_count,
                            m.new_users_count,
                            m.peak_members_online,
                            m.avg_members_online,
                            status
                        );
                    } else {
                        let _ = write!(
                            out,
                            "{},{},{},{},{},{:.1},{}\r\n",
                            csv_cell(&m.year_month),
                            m.posts_count,
                            m.topics_count,
                            m.active_users_count,
                            m.peak_members_online,
                            m.avg_members_online,
                            status
                        );
                    }
                }
                "boardwright-activity-history.csv"
            }
            "boards" => {
                let boards = Self::load_boards_breakdown(pool, allowed_board_ids, None).await?;
                out.push_str("board_id,board_name,posts,topics,peak_monthly_authors,share_pct\r\n");
                for b in boards {
                    let _ = write!(
                        out,
                        "{},{},{},{},{},{:.1}\r\n",
                        b.board_id,
                        csv_cell(&b.name),
                        b.posts_count,
                        b.topics_count,
                        b.active_users_count,
                        b.share_pct
                    );
                }
                "boardwright-activity-boards.csv"
            }
            "rhythm" => {
                let hm = Self::load_rhythm_heatmap(pool, allowed_board_ids).await?;
                out.push_str("day_of_week,hour_utc,posts\r\n");
                for row in hm.rows {
                    for cell in row.cells {
                        let _ = write!(
                            out,
                            "{},{:02}:00,{}\r\n",
                            csv_cell(row.day_label),
                            cell.hour_utc,
                            cell.posts_count
                        );
                    }
                }
                "boardwright-activity-rhythm.csv"
            }
            "samples" => {
                let samples = Self::load_online_samples(pool, 24 * 30).await?;
                out.push_str(
                    "sampled_at_utc,members_online,hidden_online,spiders_online,guests_online\r\n",
                );
                for s in samples {
                    let _ = write!(
                        out,
                        "{},{},{},{},{}\r\n",
                        csv_cell(&s.sampled_at.to_rfc3339()),
                        s.members_online,
                        s.hidden_online,
                        s.spiders_online,
                        s.guests_online
                    );
                }
                "boardwright-activity-samples.csv"
            }
            _ => {
                let summary = Self::load_panel_summary(pool, allowed_board_ids, 90).await?;
                if show_registers {
                    out.push_str("date,posts,topics,active_authors,new_members\r\n");
                } else {
                    out.push_str("date,posts,topics,active_authors\r\n");
                }
                for d in summary.daily {
                    if show_registers {
                        let _ = write!(
                            out,
                            "{},{},{},{},{}\r\n",
                            d.day,
                            d.posts_count,
                            d.topics_count,
                            d.active_users_count,
                            d.new_users_count
                        );
                    } else {
                        let _ = write!(
                            out,
                            "{},{},{},{}\r\n",
                            d.day, d.posts_count, d.topics_count, d.active_users_count
                        );
                    }
                }
                "boardwright-activity-daily.csv"
            }
        };

        Ok((filename.to_string(), out))
    }
}

#[must_use]
fn heatmap_level(count: i64, max_cell: i64) -> u8 {
    if count <= 0 || max_cell <= 0 {
        return 0;
    }
    let ratio = (count as f64) / (max_cell as f64);
    if ratio >= 0.75 {
        4
    } else if ratio >= 0.50 {
        3
    } else if ratio >= 0.25 {
        2
    } else {
        1
    }
}

/// Neutralizes CSV formula-injection prefixes and applies RFC-4180 quoting.
#[must_use]
pub fn csv_cell(raw: &str) -> String {
    let trimmed = raw.replace(['\r', '\n'], " ");
    let safe = if trimmed.starts_with(['=', '+', '-', '@', '\t']) {
        format!("'{trimmed}")
    } else {
        trimmed
    };
    if safe.contains([',', '"', '\'']) || safe.starts_with(' ') || safe.ends_with(' ') {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

/// Renders a compact, accessible inline SVG bar/line sparkline with zero external dependencies.
#[must_use]
pub fn render_sparkline_svg(points: &[i32]) -> String {
    const W: f64 = 240.0;
    const H: f64 = 48.0;
    if points.is_empty() {
        return "<svg class=\"bw-sparkline-svg\" viewBox=\"0 0 240 48\" width=\"240\" height=\"48\" role=\"img\" aria-label=\"No recent activity\"><line x1=\"0\" y1=\"44\" x2=\"240\" y2=\"44\" stroke=\"currentColor\" stroke-opacity=\"0.25\" stroke-width=\"1\"/></svg>".to_string();
    }

    let max_val = points.iter().copied().max().unwrap_or(1).max(1) as f64;
    let n = points.len();
    let mut coords = String::new();
    let mut bars = String::new();
    let step = if n <= 1 {
        W
    } else {
        (W - 8.0) / ((n - 1) as f64)
    };
    let bar_w = (W / (n.max(1) as f64) * 0.65).clamp(2.0, 14.0);

    for (i, &val) in points.iter().enumerate() {
        let x = if n <= 1 {
            W / 2.0
        } else {
            4.0 + (i as f64) * step
        };
        let norm = (val.max(0) as f64) / max_val;
        let bar_h = (norm * (H - 8.0)).max(2.0);
        let y = (H - 4.0) - bar_h;
        if !coords.is_empty() {
            coords.push(' ');
        }
        let _ = write!(coords, "{x:.1},{y:.1}");
        let bx = (x - bar_w / 2.0).clamp(0.0, W - bar_w);
        let _ = write!(
            bars,
            "<rect x=\"{bx:.1}\" y=\"{y:.1}\" width=\"{bar_w:.1}\" height=\"{bar_h:.1}\" fill=\"currentColor\" fill-opacity=\"0.28\"/>"
        );
    }

    format!(
        "<svg class=\"bw-sparkline-svg\" viewBox=\"0 0 240 48\" width=\"240\" height=\"48\" role=\"img\" aria-label=\"Daily posting sparkline\">{bars}<polyline fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\" points=\"{coords}\"/></svg>"
    )
}

/// Renders a responsive wide inline SVG bar chart for monthly or daily history trends.
#[must_use]
pub fn render_wide_bar_svg(points: &[(String, i32)], aria_label: &str) -> String {
    const W: f64 = 720.0;
    const H: f64 = 140.0;
    const PAD_BOTTOM: f64 = 18.0;
    const PAD_TOP: f64 = 10.0;
    let safe_label = aria_label.replace('"', "");

    if points.is_empty() {
        return format!(
            "<svg class=\"bw-chart-svg\" viewBox=\"0 0 720 140\" role=\"img\" aria-label=\"{safe_label}\"><line x1=\"8\" y1=\"122\" x2=\"712\" y2=\"122\" stroke=\"currentColor\" stroke-opacity=\"0.25\" stroke-width=\"1\"/><text x=\"360\" y=\"72\" text-anchor=\"middle\" fill=\"currentColor\" fill-opacity=\"0.6\" font-size=\"12\">No historical data yet</text></svg>"
        );
    }

    let max_val = points.iter().map(|(_, v)| *v).max().unwrap_or(1).max(1) as f64;
    let n = points.len();
    let plot_w = W - 16.0;
    let plot_h = H - PAD_BOTTOM - PAD_TOP;
    let slot_w = plot_w / (n as f64);
    let bar_w = (slot_w * 0.72).clamp(2.0, 28.0);

    let mut bars = String::new();
    for (i, (label, val)) in points.iter().enumerate() {
        let norm = ((*val).max(0) as f64) / max_val;
        let bh = (norm * plot_h).max(2.0);
        let x = 8.0 + (i as f64) * slot_w + (slot_w - bar_w) / 2.0;
        let y = PAD_TOP + (plot_h - bh);
        let esc_label = label.replace(['<', '>', '&', '"'], "");
        let _ = write!(
            bars,
            "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{bar_w:.1}\" height=\"{bh:.1}\" rx=\"1.5\" fill=\"currentColor\" fill-opacity=\"0.55\"><title>{esc_label}: {val} posts</title></rect>"
        );
    }

    let first_lbl = points
        .first()
        .map_or("", |(l, _)| l.as_str())
        .replace(['<', '>', '&'], "");
    let last_lbl = points
        .last()
        .map_or("", |(l, _)| l.as_str())
        .replace(['<', '>', '&'], "");

    format!(
        "<svg class=\"bw-chart-svg\" viewBox=\"0 0 720 140\" role=\"img\" aria-label=\"{safe_label}\">\
         <line x1=\"8\" y1=\"{base:.1}\" x2=\"712\" y2=\"{base:.1}\" stroke=\"currentColor\" stroke-opacity=\"0.2\" stroke-width=\"1\"/>\
         {bars}\
         <text x=\"8\" y=\"136\" fill=\"currentColor\" fill-opacity=\"0.7\" font-size=\"10\">{first_lbl}</text>\
         <text x=\"712\" y=\"136\" text-anchor=\"end\" fill=\"currentColor\" fill-opacity=\"0.7\" font-size=\"10\">{last_lbl} (peak {peak})</text>\
         </svg>",
        base = PAD_TOP + plot_h,
        peak = max_val as i64
    )
}

/// Renders an inline SVG trend line for 5-minute online presence samples.
#[must_use]
pub fn render_samples_svg(samples: &[OnlineSamplePoint]) -> String {
    let vals: Vec<i32> = samples.iter().map(|s| s.members_online).collect();
    if vals.is_empty() {
        return "<svg class=\"bw-chart-svg\" viewBox=\"0 0 720 100\" role=\"img\" aria-label=\"Online members trend\"><line x1=\"8\" y1=\"82\" x2=\"712\" y2=\"82\" stroke=\"currentColor\" stroke-opacity=\"0.25\" stroke-width=\"1\"/><text x=\"360\" y=\"52\" text-anchor=\"middle\" fill=\"currentColor\" fill-opacity=\"0.6\" font-size=\"12\">Waiting for 5-minute online samples...</text></svg>".to_string();
    }

    const W: f64 = 720.0;
    let max_val = vals.iter().copied().max().unwrap_or(1).max(1) as f64;
    let n = vals.len();
    let step = if n <= 1 {
        0.0
    } else {
        (W - 16.0) / ((n - 1) as f64)
    };
    let mut coords = String::new();
    for (i, &v) in vals.iter().enumerate() {
        let x = if n <= 1 {
            W / 2.0
        } else {
            8.0 + (i as f64) * step
        };
        let norm = (v.max(0) as f64) / max_val;
        let y = 84.0 - norm * 70.0;
        if !coords.is_empty() {
            coords.push(' ');
        }
        let _ = write!(coords, "{x:.1},{y:.1}");
    }
    format!(
        "<svg class=\"bw-chart-svg\" viewBox=\"0 0 720 100\" role=\"img\" aria-label=\"Online members trend\">\
         <line x1=\"8\" y1=\"84\" x2=\"712\" y2=\"84\" stroke=\"currentColor\" stroke-opacity=\"0.2\" stroke-width=\"1\"/>\
         <polyline fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\" points=\"{coords}\"/>\
         <text x=\"712\" y=\"97\" text-anchor=\"end\" fill=\"currentColor\" fill-opacity=\"0.7\" font-size=\"10\">Peak {peak} online ({n} samples)</text>\
         </svg>",
        peak = max_val as i64
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_cell_neutralizes_formula_injection_and_quotes_commas() {
        assert_eq!(csv_cell("General Chat"), "General Chat");
        assert_eq!(csv_cell("News, Updates"), "\"News, Updates\"");
        assert_eq!(csv_cell("=CMD|'/C calc'!A0"), "\"'=CMD|'/C calc'!A0\"");
        assert_eq!(csv_cell("+1+1"), "\"'+1+1\"");
        assert_eq!(csv_cell("-2+3"), "\"'-2+3\"");
        assert_eq!(csv_cell("@SUM(A1:A2)"), "\"'@SUM(A1:A2)\"");
    }

    #[test]
    fn heatmap_levels_scale_cleanly() {
        assert_eq!(heatmap_level(0, 100), 0);
        assert_eq!(heatmap_level(1, 100), 1);
        assert_eq!(heatmap_level(25, 100), 2);
        assert_eq!(heatmap_level(50, 100), 3);
        assert_eq!(heatmap_level(75, 100), 4);
        assert_eq!(heatmap_level(100, 100), 4);
    }

    #[test]
    fn svg_charts_render_cleanly_for_empty_and_populated_series() {
        assert!(render_wide_bar_svg(&[], "Test").contains("No historical data yet"));
        let svg = render_wide_bar_svg(
            &[("2026-01".to_string(), 12), ("2026-02".to_string(), 30)],
            "Test",
        );
        assert!(svg.contains("<rect") && svg.contains("2026-01") && svg.contains("peak 30"));
    }
}
