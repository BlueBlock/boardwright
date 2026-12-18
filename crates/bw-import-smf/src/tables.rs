//! Stock SMF 2.0/2.1 table inventory classification matching `SMF_MIGRATION_DESIGN.md`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableBucket {
    Wave1Core,
    Wave2Interactive,
    OptionalPlugin,
    SkippedEphemeral,
    UnmappedThirdParty,
}

const WAVE1_CORE: &[&str] = &[
    "categories",
    "boards",
    "topics",
    "messages",
    "members",
    "membergroups",
    "attachments",
    "polls",
    "poll_choices",
    "message_icons",
    "smileys",
    "smiley_files",
    "settings",
];

const WAVE2_INTERACTIVE: &[&str] = &[
    "permissions",
    "board_permissions",
    "board_permissions_view",
    "permission_profiles",
    "moderators",
    "moderator_groups",
    "group_moderators",
    "personal_messages",
    "pm_recipients",
    "pm_labels",
    "pm_labeled_messages",
    "pm_rules",
    "ban_groups",
    "ban_items",
    "log_topics",
    "log_boards",
    "log_mark_read",
    "log_notify",
    "log_polls",
    "custom_fields",
    "user_alerts",
    "user_alerts_prefs",
    "mentions",
    "user_drafts",
    "approval_queue",
    "log_reported",
    "log_reported_comments",
    "log_actions",
    "log_member_notices",
    "log_group_requests",
];

const OPTIONAL_PLUGIN: &[&str] = &[
    "user_likes",
    "rates_types",
    "rates",
    "message_bookmarks",
    "topic_ratings",
    "log_activity",
    "calendar",
    "calendar_holidays",
    "subscriptions",
    "log_subscribed",
];

const SKIPPED_EPHEMERAL: &[&str] = &[
    "admin_info_files",
    "background_tasks",
    "log_banned",
    "log_comments",
    "log_digest",
    "log_errors",
    "log_floodcontrol",
    "log_online",
    "log_packages",
    "log_scheduled_tasks",
    "log_search_messages",
    "log_search_results",
    "log_search_subjects",
    "log_search_topics",
    "log_search_words",
    "log_spider_hits",
    "log_spider_stats",
    "member_logins",
    "mail_queue",
    "package_servers",
    "qanda",
    "scheduled_tasks",
    "sessions",
    "spiders",
    "themes",
];

#[must_use]
pub fn classify_table(prefix: &str, full_table_name: &str) -> TableBucket {
    let Some(stem) = full_table_name.strip_prefix(prefix) else {
        return TableBucket::UnmappedThirdParty;
    };
    let lower = stem.to_ascii_lowercase();
    if WAVE1_CORE.contains(&lower.as_str()) {
        TableBucket::Wave1Core
    } else if WAVE2_INTERACTIVE.contains(&lower.as_str()) {
        TableBucket::Wave2Interactive
    } else if OPTIONAL_PLUGIN.contains(&lower.as_str()) {
        TableBucket::OptionalPlugin
    } else if SKIPPED_EPHEMERAL.contains(&lower.as_str()) {
        TableBucket::SkippedEphemeral
    } else {
        TableBucket::UnmappedThirdParty
    }
}
