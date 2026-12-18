//! Typed forum settings loaded from PostgreSQL `settings` JSONB key/value rows.

use std::collections::HashMap;

use bw_core::types::{BodyFormat, UserId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;

use crate::error::DbError;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RegistrationMode {
    Open,
    Approval,
    InviteOnly,
    Closed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeletionMode {
    SoftDelete,
    RecycleBin,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GuestDisplayMode {
    Hide,
    Label,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MirrorExternalImagesMode {
    Off,
    MirrorNew,
    MirrorAll,
}

impl MirrorExternalImagesMode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::MirrorNew => "mirror_new",
            Self::MirrorAll => "mirror_all",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "mirror_new" => Self::MirrorNew,
            "mirror_all" => Self::MirrorAll,
            _ => Self::Off,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteSettings {
    pub site_name: String,
    pub allow_guest_access: bool,
    pub hide_stats_from_guests: bool,
    pub registration_mode: RegistrationMode,
    pub require_email_verification: bool,
    pub unread_lookback_days: i32,
    pub default_post_format: BodyFormat,
    pub allow_format_choice: bool,
    pub edit_grace_seconds: i64,
    pub topics_per_page: i32,
    pub posts_per_page: i32,
    pub theme_default_id: String,
    pub theme_default_color_scheme: String,
    pub theme_allow_user_selection: bool,
    pub deletion_mode: DeletionMode,
    pub search_ts_config: String,
    pub guest_display_mode: GuestDisplayMode,
    pub guest_display_spider_label: String,
    pub guest_display_unknown_label: String,
    pub activity_track_guests: bool,
    pub activity_show_registers: bool,
    pub mirror_external_images: MirrorExternalImagesMode,
    pub mirror_max_bytes: i64,
    pub mirror_storage_budget_mb: i64,
    pub mirror_blocked_domains: String,
    pub live_updates_enabled: bool,
    pub live_updates_auto_load: bool,
    pub live_updates_presence_refresh: bool,
    pub live_updates_desktop_notifications: bool,
    pub live_updates_popovers: bool,
    pub live_updates_mod_badge: bool,
    pub feature_visual_composer: bool,
    pub feature_threadmarks: bool,
    pub feature_solutions: bool,
    pub feature_topic_ratings: bool,
    pub feature_tags: bool,
    pub feature_backlinks: bool,
    pub feature_saved_searches: bool,
    pub feature_ip_allowlist: bool,
    pub feature_mentions: bool,
    pub feature_webhooks: bool,
    pub feature_wasm_plugins: bool,
}

impl Default for SiteSettings {
    fn default() -> Self {
        Self {
            site_name: "Boardwright Forum".to_string(),
            allow_guest_access: true,
            hide_stats_from_guests: true,
            registration_mode: RegistrationMode::Open,
            require_email_verification: true,
            unread_lookback_days: 0,
            default_post_format: BodyFormat::Markdown,
            allow_format_choice: true,
            edit_grace_seconds: 180,
            topics_per_page: 25,
            posts_per_page: 20,
            theme_default_id: "default".to_string(),
            theme_default_color_scheme: "midnight".to_string(),
            theme_allow_user_selection: true,
            deletion_mode: DeletionMode::SoftDelete,
            search_ts_config: "english".to_string(),
            guest_display_mode: GuestDisplayMode::Hide,
            guest_display_spider_label: "Spiders".to_string(),
            guest_display_unknown_label: "Guests".to_string(),
            activity_track_guests: false,
            activity_show_registers: false,
            mirror_external_images: MirrorExternalImagesMode::Off,
            mirror_max_bytes: 8 * 1024 * 1024,
            mirror_storage_budget_mb: 512,
            mirror_blocked_domains: String::new(),
            live_updates_enabled: true,
            live_updates_auto_load: true,
            live_updates_presence_refresh: true,
            live_updates_desktop_notifications: true,
            live_updates_popovers: true,
            live_updates_mod_badge: true,
            feature_visual_composer: true,
            feature_threadmarks: true,
            feature_solutions: true,
            feature_topic_ratings: true,
            feature_tags: true,
            feature_backlinks: true,
            feature_saved_searches: true,
            feature_ip_allowlist: true,
            feature_mentions: true,
            feature_webhooks: true,
            feature_wasm_plugins: true,
        }
    }
}

pub struct SettingsRepo;

impl SettingsRepo {
    pub async fn load_all(pool: &PgPool) -> Result<SiteSettings, DbError> {
        let rows: Vec<(String, Value)> = sqlx::query_as("SELECT key, value FROM settings")
            .fetch_all(pool)
            .await?;

        let map: HashMap<String, Value> = rows.into_iter().collect();
        let mut s = SiteSettings::default();

        if let Some(v) = get_string(&map, "site.name") {
            s.site_name = v;
        }
        if let Some(v) = get_bool(&map, "site.allow_guest_access") {
            s.allow_guest_access = v;
        }
        if let Some(v) = get_bool(&map, "site.hide_stats_from_guests") {
            s.hide_stats_from_guests = v;
        }
        if let Some(v) = map
            .get("registration.mode")
            .and_then(|val| serde_json::from_value::<RegistrationMode>(val.clone()).ok())
        {
            s.registration_mode = v;
        }
        if let Some(v) = get_bool(&map, "registration.require_email_verification") {
            s.require_email_verification = v;
        }
        if let Some(v) = get_i64(&map, "registration.unread_lookback_days") {
            s.unread_lookback_days = i32::try_from(v).unwrap_or(0).max(0);
        }
        if let Some(v) = map
            .get("content.default_post_format")
            .and_then(|val| serde_json::from_value::<BodyFormat>(val.clone()).ok())
        {
            s.default_post_format = v;
        }
        if let Some(v) = get_bool(&map, "content.allow_format_choice") {
            s.allow_format_choice = v;
        }
        if let Some(v) = get_i64(&map, "content.edit_grace_seconds") {
            s.edit_grace_seconds = v.max(0);
        }
        if let Some(v) = get_i64(&map, "pagination.topics_per_page") {
            s.topics_per_page = i32::try_from(v).unwrap_or(25).clamp(5, 100);
        }
        if let Some(v) = get_i64(&map, "pagination.posts_per_page") {
            s.posts_per_page = i32::try_from(v).unwrap_or(20).clamp(5, 100);
        }
        if let Some(v) = get_string(&map, "theme.default_id") {
            s.theme_default_id = v;
        }
        if let Some(v) = get_string(&map, "theme.default_color_scheme") {
            s.theme_default_color_scheme = v;
        }
        if let Some(v) = get_bool(&map, "theme.allow_user_selection") {
            s.theme_allow_user_selection = v;
        }
        if let Some(v) = map
            .get("mod.deletion_mode")
            .and_then(|val| serde_json::from_value::<DeletionMode>(val.clone()).ok())
        {
            s.deletion_mode = v;
        }
        if let Some(v) = get_string(&map, "search.ts_config") {
            s.search_ts_config = v;
        }
        if let Some(v) = map
            .get("presence.guest_display_mode")
            .and_then(|val| serde_json::from_value::<GuestDisplayMode>(val.clone()).ok())
        {
            s.guest_display_mode = v;
        }
        if let Some(v) = get_string(&map, "presence.spider_label")
            && !v.trim().is_empty()
        {
            s.guest_display_spider_label = v;
        }
        if let Some(v) = get_string(&map, "presence.unknown_label")
            && !v.trim().is_empty()
        {
            s.guest_display_unknown_label = v;
        }
        if let Some(v) = get_bool(&map, "activity.track_guests") {
            s.activity_track_guests = v;
        }
        if let Some(v) = get_bool(&map, "activity.show_registers") {
            s.activity_show_registers = v;
        }
        if let Some(v) = get_string(&map, "media.mirror_external_images") {
            s.mirror_external_images = MirrorExternalImagesMode::parse(&v);
        }
        if let Some(v) = get_i64(&map, "media.mirror_max_bytes") {
            s.mirror_max_bytes = v.clamp(64 * 1024, 50 * 1024 * 1024);
        }
        if let Some(v) = get_i64(&map, "media.mirror_storage_budget_mb") {
            s.mirror_storage_budget_mb = v.clamp(16, 102_400);
        }
        if let Some(v) = get_string(&map, "media.mirror_blocked_domains") {
            s.mirror_blocked_domains = v;
        }
        if let Some(v) = get_bool(&map, "live_updates.enabled") {
            s.live_updates_enabled = v;
        }
        if let Some(v) = get_bool(&map, "live_updates.auto_load") {
            s.live_updates_auto_load = v;
        }
        if let Some(v) = get_bool(&map, "live_updates.presence_refresh") {
            s.live_updates_presence_refresh = v;
        }
        if let Some(v) = get_bool(&map, "live_updates.desktop_notifications") {
            s.live_updates_desktop_notifications = v;
        }
        if let Some(v) = get_bool(&map, "live_updates.popovers") {
            s.live_updates_popovers = v;
        }
        if let Some(v) = get_bool(&map, "live_updates.mod_badge") {
            s.live_updates_mod_badge = v;
        }
        if let Some(v) = get_bool(&map, "feature.visual_composer") {
            s.feature_visual_composer = v;
        }
        if let Some(v) = get_bool(&map, "feature.threadmarks") {
            s.feature_threadmarks = v;
        }
        if let Some(v) = get_bool(&map, "feature.solutions") {
            s.feature_solutions = v;
        }
        if let Some(v) = get_bool(&map, "feature.topic_ratings") {
            s.feature_topic_ratings = v;
        }
        if let Some(v) = get_bool(&map, "feature.tags") {
            s.feature_tags = v;
        }
        if let Some(v) = get_bool(&map, "feature.backlinks") {
            s.feature_backlinks = v;
        }
        if let Some(v) = get_bool(&map, "feature.saved_searches") {
            s.feature_saved_searches = v;
        }
        if let Some(v) = get_bool(&map, "feature.ip_allowlist") {
            s.feature_ip_allowlist = v;
        }
        if let Some(v) = get_bool(&map, "feature.mentions") {
            s.feature_mentions = v;
        }
        if let Some(v) = get_bool(&map, "feature.webhooks") {
            s.feature_webhooks = v;
        }
        if let Some(v) = get_bool(&map, "feature.wasm_plugins") {
            s.feature_wasm_plugins = v;
        }

        Ok(s)
    }

    pub async fn get_raw(pool: &PgPool, key: &str) -> Result<Option<Value>, DbError> {
        let value: Option<Value> = sqlx::query_scalar("SELECT value FROM settings WHERE key = $1")
            .bind(key)
            .fetch_optional(pool)
            .await?;
        Ok(value)
    }

    pub async fn set_raw(
        pool: &PgPool,
        key: &str,
        value: Value,
        updated_by: Option<UserId>,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO settings (key, value, updated_at, updated_by)
             VALUES ($1, $2, NOW(), $3)
             ON CONFLICT (key) DO UPDATE
             SET value = EXCLUDED.value,
                 updated_at = NOW(),
                 updated_by = EXCLUDED.updated_by",
        )
        .bind(key)
        .bind(value)
        .bind(updated_by.map(|u| u.0))
        .execute(pool)
        .await?;
        Ok(())
    }
}

fn get_string(map: &HashMap<String, Value>, key: &str) -> Option<String> {
    map.get(key).and_then(Value::as_str).map(ToOwned::to_owned)
}

fn get_bool(map: &HashMap<String, Value>, key: &str) -> Option<bool> {
    map.get(key).and_then(Value::as_bool)
}

fn get_i64(map: &HashMap<String, Value>, key: &str) -> Option<i64> {
    map.get(key).and_then(Value::as_i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hide_stats_from_guests_defaults_to_true() {
        let defaults = SiteSettings::default();
        assert!(defaults.hide_stats_from_guests);
    }
}
