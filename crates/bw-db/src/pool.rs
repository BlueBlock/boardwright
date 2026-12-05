//! PostgreSQL connection pool initialization and embedded migration runner.

use std::time::Duration;

use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;

use crate::error::DbError;

pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// Opens a PostgreSQL connection pool with sensible defaults for Boardwright.
pub async fn connect_pool(database_url: &str, max_connections: u32) -> Result<PgPool, DbError> {
    let pool = PgPoolOptions::new()
        .max_connections(max_connections.max(1))
        .acquire_timeout(Duration::from_secs(10))
        .connect(database_url)
        .await?;
    Ok(pool)
}

/// Applies all pending database migrations cleanly.
pub async fn run_migrations(pool: &PgPool) -> Result<(), DbError> {
    MIGRATOR.run(pool).await?;
    Ok(())
}

/// Applies all pending SQL migrations owned by compiled-in plugins in order.
pub async fn run_plugin_migrations(
    pool: &PgPool,
    registry: &bw_core::plugin::PluginRegistry,
) -> Result<usize, DbError> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS _plugin_migrations (
            plugin_id  TEXT NOT NULL,
            version    BIGINT NOT NULL,
            applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            PRIMARY KEY (plugin_id, version)
        )",
    )
    .execute(pool)
    .await?;

    let mut applied = 0usize;
    for plugin in registry.plugins() {
        let meta = plugin.metadata();
        let mut migrations = plugin.migrations();
        migrations.sort_by_key(|m| m.version);
        for m in migrations {
            let exists: Option<i64> = sqlx::query_scalar(
                "SELECT version FROM _plugin_migrations WHERE plugin_id = $1 AND version = $2",
            )
            .bind(meta.id)
            .bind(m.version)
            .fetch_optional(pool)
            .await?;
            if exists.is_some() {
                continue;
            }
            let mut tx = pool.begin().await?;
            sqlx::raw_sql(m.sql).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO _plugin_migrations (plugin_id, version) VALUES ($1, $2)")
                .bind(meta.id)
                .bind(m.version)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            applied += 1;
        }
    }
    Ok(applied)
}
