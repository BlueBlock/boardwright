//! Plugin scoped KV storage (`plg_kv_store`) and tamper-pinned WASM plugin state (`installed_plugins`).

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};

use crate::error::DbError;

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct InstalledPluginRecord {
    pub plugin_id: String,
    pub version: String,
    pub source_kind: String,
    #[serde(skip_serializing)]
    pub bundle_sha256: Option<Vec<u8>>,
    pub approved_capabilities: Vec<String>,
    pub approved_http_allowlist: Vec<String>,
    pub status: String,
    pub quarantine_reason: String,
    pub installed_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub struct PluginKvRepo;

impl PluginKvRepo {
    pub async fn get(
        pool: &PgPool,
        plugin_id: &str,
        namespace: &str,
        key: &str,
    ) -> Result<Option<Value>, DbError> {
        let val: Option<Value> = sqlx::query_scalar(
            "SELECT value FROM plg_kv_store
             WHERE plugin_id = $1 AND namespace = $2 AND key = $3",
        )
        .bind(plugin_id)
        .bind(namespace)
        .bind(key)
        .fetch_optional(pool)
        .await?;
        Ok(val)
    }

    pub async fn set(
        pool: &PgPool,
        plugin_id: &str,
        namespace: &str,
        key: &str,
        value: Value,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO plg_kv_store (plugin_id, namespace, key, value, updated_at)
             VALUES ($1, $2, $3, $4, NOW())
             ON CONFLICT (plugin_id, namespace, key) DO UPDATE SET
                value = EXCLUDED.value,
                updated_at = NOW()",
        )
        .bind(plugin_id)
        .bind(namespace)
        .bind(key)
        .bind(value)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn delete(
        pool: &PgPool,
        plugin_id: &str,
        namespace: &str,
        key: &str,
    ) -> Result<bool, DbError> {
        let res = sqlx::query(
            "DELETE FROM plg_kv_store
             WHERE plugin_id = $1 AND namespace = $2 AND key = $3",
        )
        .bind(plugin_id)
        .bind(namespace)
        .bind(key)
        .execute(pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn list_prefix(
        pool: &PgPool,
        plugin_id: &str,
        namespace: &str,
        prefix: &str,
        limit: i64,
    ) -> Result<Vec<(String, Value)>, DbError> {
        let pat = format!("{prefix}%");
        let rows: Vec<(String, Value)> = sqlx::query_as(
            "SELECT key, value
             FROM plg_kv_store
             WHERE plugin_id = $1 AND namespace = $2 AND key LIKE $3
             ORDER BY key ASC
             LIMIT $4",
        )
        .bind(plugin_id)
        .bind(namespace)
        .bind(pat)
        .bind(limit.clamp(1, 500))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    pub async fn purge_plugin(pool: &PgPool, plugin_id: &str) -> Result<u64, DbError> {
        let res = sqlx::query("DELETE FROM plg_kv_store WHERE plugin_id = $1")
            .bind(plugin_id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected())
    }
}

pub struct InstalledPluginRepo;

impl InstalledPluginRepo {
    pub async fn upsert_discovered(
        pool: &PgPool,
        plugin_id: &str,
        version: &str,
        source_kind: &str,
        bundle_sha256: Option<&[u8]>,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO installed_plugins (plugin_id, version, source_kind, bundle_sha256, status)
             VALUES ($1, $2, $3, $4, 'disabled')
             ON CONFLICT (plugin_id) DO UPDATE SET
                version = EXCLUDED.version,
                source_kind = EXCLUDED.source_kind,
                updated_at = NOW()",
        )
        .bind(plugin_id)
        .bind(version)
        .bind(source_kind)
        .bind(bundle_sha256)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn enable_and_pin(
        pool: &PgPool,
        plugin_id: &str,
        version: &str,
        source_kind: &str,
        bundle_sha256: &[u8],
        approved_capabilities: &[String],
        approved_http_allowlist: &[String],
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO installed_plugins (
                plugin_id, version, source_kind, bundle_sha256,
                approved_capabilities, approved_http_allowlist, status, quarantine_reason, updated_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, 'enabled', '', NOW())
             ON CONFLICT (plugin_id) DO UPDATE SET
                version = EXCLUDED.version,
                source_kind = EXCLUDED.source_kind,
                bundle_sha256 = EXCLUDED.bundle_sha256,
                approved_capabilities = EXCLUDED.approved_capabilities,
                approved_http_allowlist = EXCLUDED.approved_http_allowlist,
                status = 'enabled',
                quarantine_reason = '',
                updated_at = NOW()",
        )
        .bind(plugin_id)
        .bind(version)
        .bind(source_kind)
        .bind(bundle_sha256)
        .bind(approved_capabilities)
        .bind(approved_http_allowlist)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn disable(pool: &PgPool, plugin_id: &str) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE installed_plugins SET status = 'disabled', updated_at = NOW() WHERE plugin_id = $1",
        )
        .bind(plugin_id)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn quarantine(pool: &PgPool, plugin_id: &str, reason: &str) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE installed_plugins
             SET status = 'quarantined', quarantine_reason = $2, updated_at = NOW()
             WHERE plugin_id = $1",
        )
        .bind(plugin_id)
        .bind(reason)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn mark_pending_reapproval(pool: &PgPool, plugin_id: &str) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE installed_plugins
             SET status = 'pending_reapproval', updated_at = NOW()
             WHERE plugin_id = $1",
        )
        .bind(plugin_id)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn remove(pool: &PgPool, plugin_id: &str) -> Result<(), DbError> {
        sqlx::query("DELETE FROM installed_plugins WHERE plugin_id = $1")
            .bind(plugin_id)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn get(
        pool: &PgPool,
        plugin_id: &str,
    ) -> Result<Option<InstalledPluginRecord>, DbError> {
        Ok(sqlx::query_as::<_, InstalledPluginRecord>(
            "SELECT plugin_id, version, source_kind, bundle_sha256,
                    approved_capabilities, approved_http_allowlist, status, quarantine_reason,
                    installed_at, updated_at
             FROM installed_plugins WHERE plugin_id = $1",
        )
        .bind(plugin_id)
        .fetch_optional(pool)
        .await?)
    }

    pub async fn list_all(pool: &PgPool) -> Result<Vec<InstalledPluginRecord>, DbError> {
        Ok(sqlx::query_as::<_, InstalledPluginRecord>(
            "SELECT plugin_id, version, source_kind, bundle_sha256,
                    approved_capabilities, approved_http_allowlist, status, quarantine_reason,
                    installed_at, updated_at
             FROM installed_plugins ORDER BY plugin_id ASC",
        )
        .fetch_all(pool)
        .await?)
    }
}
