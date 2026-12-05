//! First-party `bw-activity` plugin: daily posting/user rollups and RBAC-filtered SVG sparkline.

use std::fmt::Write as _;

use async_trait::async_trait;
use bw_core::plugin::{
    BoardwrightPlugin, DomainEvent, PluginError, PluginMetadata, PluginMigration,
    PluginPermissionDef,
};
use bw_db::error::DbError;
use chrono::NaiveDate;
use serde::Serialize;
use sqlx::{FromRow, PgPool};

pub const ACTIVITY_PAGE_TEMPLATE: &str = r#"{% extends "layouts/base.html" %}
{% block content %}
<section class="bw-card">
  <div class="bw-card-header">
    <h1>Community Activity ({{ days }}-Day History)</h1>
    <a class="bw-btn bw-btn--sm" href="{{ url_for('/') }}">Back to Boards</a>
  </div>
  <div class="bw-activity-panel">
    <div class="bw-activity-stats">
      <div><strong>{{ total_posts }}</strong><span>Posts</span></div>
      <div><strong>{{ total_topics }}</strong><span>New Topics</span></div>
      <div><strong>{{ avg_active_users }}</strong><span>Avg Daily Authors</span></div>
      <div><strong>{{ total_new_users }}</strong><span>New Members</span></div>
    </div>
    <div class="bw-sparkline" aria-label="Daily activity trend">
      {{ sparkline_svg | safe }}
    </div>
  </div>
</section>

<section class="bw-card" style="margin-top:1rem;">
  <div class="bw-card-header"><h2>Top Active Boards</h2></div>
  <table class="bw-table">
    <thead>
      <tr><th>Board</th><th>Posts</th><th>Topics</th></tr>
    </thead>
    <tbody>
      {% for b in top_boards %}
      <tr>
        <td><a href="{{ b.url }}">{{ b.name }}</a></td>
        <td>{{ b.posts_count }}</td>
        <td>{{ b.topics_count }}</td>
      </tr>
      {% else %}
      <tr><td colspan="3" class="bw-muted">No recorded activity in the selected window yet.</td></tr>
      {% endfor %}
    </tbody>
  </table>
</section>

<section class="bw-card" style="margin-top:1rem;">
  <div class="bw-card-header"><h2>Daily Breakdown</h2></div>
  <table class="bw-table">
    <thead>
      <tr><th>Date</th><th>Posts</th><th>New Topics</th><th>Active Authors</th></tr>
    </thead>
    <tbody>
      {% for d in daily %}
      <tr>
        <td>{{ d.day }}</td>
        <td>{{ d.posts_count }}</td>
        <td>{{ d.topics_count }}</td>
        <td>{{ d.active_users_count }}</td>
      </tr>
      {% else %}
      <tr><td colspan="4" class="bw-muted">No daily rollups computed yet.</td></tr>
      {% endfor %}
    </tbody>
  </table>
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
            version: "1.0.0",
            description: "Daily posting rollups and RBAC-filtered pure-SVG sparkline panel.",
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
            // Keep today's rollup fresh asynchronously on new posts/topics.
            let _ = ActivityRepo::rollup_daily(&self.pool, 1).await;
        }
        Ok(())
    }
}

pub struct ActivityRepo;

impl ActivityRepo {
    /// Aggregates ground-truth daily post, topic, author, and signup counts for the past `days_back`.
    pub async fn rollup_daily(pool: &PgPool, days_back: i32) -> Result<u64, DbError> {
        let lookback = days_back.clamp(1, 3650);

        // 1. Per-board daily rollup (board_id > 0)
        let r1 = sqlx::query(
            "INSERT INTO plg_activity_daily (day, board_id, posts_count, topics_count, active_users_count, new_users_count)
             SELECT
                d.day,
                d.board_id,
                COALESCE(p.p_cnt, 0)::int,
                COALESCE(t.t_cnt, 0)::int,
                COALESCE(p.u_cnt, 0)::int,
                0
             FROM (
                 SELECT DISTINCT (created_at AT TIME ZONE 'UTC')::date AS day, board_id
                 FROM posts
                 WHERE deleted_at IS NULL
                   AND is_approved = TRUE
                   AND created_at >= (CURRENT_DATE - make_interval(days => $1))
             ) d
             LEFT JOIN LATERAL (
                 SELECT COUNT(*) AS p_cnt, COUNT(DISTINCT author_id) AS u_cnt
                 FROM posts
                 WHERE board_id = d.board_id
                   AND deleted_at IS NULL
                   AND is_approved = TRUE
                   AND (created_at AT TIME ZONE 'UTC')::date = d.day
             ) p ON TRUE
             LEFT JOIN LATERAL (
                 SELECT COUNT(*) AS t_cnt
                 FROM topics
                 WHERE board_id = d.board_id
                   AND deleted_at IS NULL
                   AND is_approved = TRUE
                   AND (created_at AT TIME ZONE 'UTC')::date = d.day
             ) t ON TRUE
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
            "INSERT INTO plg_activity_daily (day, board_id, posts_count, topics_count, active_users_count, new_users_count)
             SELECT
                d.day,
                0::bigint,
                COALESCE(p.p_cnt, 0)::int,
                COALESCE(t.t_cnt, 0)::int,
                COALESCE(p.u_cnt, 0)::int,
                COALESCE(u.nu_cnt, 0)::int
             FROM (
                 SELECT DISTINCT (created_at AT TIME ZONE 'UTC')::date AS day
                 FROM posts
                 WHERE deleted_at IS NULL
                   AND is_approved = TRUE
                   AND created_at >= (CURRENT_DATE - make_interval(days => $1))
                 UNION
                 SELECT DISTINCT (created_at AT TIME ZONE 'UTC')::date AS day
                 FROM users
                 WHERE created_at >= (CURRENT_DATE - make_interval(days => $1))
             ) d
             LEFT JOIN LATERAL (
                 SELECT COUNT(*) AS p_cnt, COUNT(DISTINCT author_id) AS u_cnt
                 FROM posts
                 WHERE deleted_at IS NULL
                   AND is_approved = TRUE
                   AND (created_at AT TIME ZONE 'UTC')::date = d.day
             ) p ON TRUE
             LEFT JOIN LATERAL (
                 SELECT COUNT(*) AS t_cnt
                 FROM topics
                 WHERE deleted_at IS NULL
                   AND is_approved = TRUE
                   AND (created_at AT TIME ZONE 'UTC')::date = d.day
             ) t ON TRUE
             LEFT JOIN LATERAL (
                 SELECT COUNT(*) AS nu_cnt
                 FROM users
                 WHERE (created_at AT TIME ZONE 'UTC')::date = d.day
             ) u ON TRUE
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
                COALESCE(MAX(f.active_users_count), 0)::int AS active_users_count,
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
