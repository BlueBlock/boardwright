//! Core Axum router, subpath mounting, auth/security middleware, forum SSR routes, and assets.

use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use tower_http::compression::CompressionLayer;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::trace::TraceLayer;

use crate::admin_handlers::{
    admin_board_moderators_post, admin_board_permission_post, admin_board_prefixes_post,
    admin_boards_get, admin_create_board_post, admin_create_category_post, admin_create_field_post,
    admin_create_group_post, admin_create_invite_post, admin_create_prefix_post,
    admin_create_profile_post, admin_create_smiley_post, admin_create_user_post,
    admin_dashboard_get, admin_delete_field_post, admin_delete_prefix_post,
    admin_delete_smiley_post, admin_fields_get, admin_global_permission_post,
    admin_maintenance_get, admin_maintenance_run_post, admin_permissions_get,
    admin_plugin_settings_post, admin_plugin_toggle_post, admin_plugins_get,
    admin_reset_user_2fa_post, admin_revoke_invite_post, admin_settings_get, admin_settings_post,
    admin_themes_board_override_post, admin_themes_get, admin_themes_reload_post,
    admin_themes_settings_post, admin_update_board_post, admin_update_user_post, admin_users_get,
    admin_wasm_plugin_action_post, admin_webhook_action_post, admin_webhook_create_post,
    admin_webhooks_get,
};
use crate::auth_handlers::{
    dev_switch_user_post, login_get, login_post, logout_post, password_reset_confirm_post,
    password_reset_get, password_reset_post, register_get, register_post, totp_setup_get,
    totp_setup_post, two_factor_get, two_factor_post, verify_email_get,
};
use crate::auth_middleware::session_and_guard_middleware;
use crate::beyond_handlers::{
    admin_board_solutions_post, passkey_delete_post, passkey_login_finish_post,
    passkey_login_start_post, passkey_register_finish_post, passkey_register_start_post,
    threadmark_delete_post, threadmark_upsert_post, topic_slow_mode_post, topic_solution_post,
};
use crate::composer_handlers::{
    attachment_download_by_id_get, attachment_download_with_name_get, attachment_draft_delete,
    attachment_upload_post, avatar_get, composer_preview_post, draft_delete, draft_save_post,
    edit_post_get, edit_post_post, new_topic_get, new_topic_post, post_quote_get,
    post_revisions_get, reply_get, reply_post,
};
use crate::ecosystem_handlers::{
    admin_federation_block_post, admin_federation_unblock_post, admin_registry_config_post,
    admin_registry_install_post, federation_board_actor_get, federation_board_followers_get,
    federation_board_inbox_post, federation_board_outbox_get, federation_post_object_get,
    federation_site_actor_get, federation_site_inbox_post, nodeinfo_v21_get,
    nodeinfo_well_known_get, tag_topics_get, topic_tags_update_post, user_mention_suggest_get,
    webfinger_get,
};
use crate::error::WebError;
use crate::feature_handlers::{admin_features_get, admin_features_post};
use crate::feed_handlers::{board_feed_get, global_feed_get, topic_feed_get};
use crate::forum_handlers::{
    board_index_get, board_view_get, members_get, post_permalink_get, profile_get, recent_get,
    search_get, topic_view_get,
};
use crate::legacy_redirect::legacy_smf_redirect_middleware;
use crate::live_handlers::{
    live_catchup_get, pm_messages_after_get, post_fragment_get, presence_panel_get,
    topic_posts_after_get,
};
use crate::metrics::metrics_counting_middleware;
use crate::mod_handlers::{
    mod_approval_get, mod_approval_user_post, mod_audit_get, mod_ban_delete_post, mod_bans_get,
    mod_bans_post, mod_dashboard_get, mod_post_action_post, mod_report_comment_post,
    mod_report_detail_get, mod_report_status_post, mod_reports_get, mod_topic_action_post,
    mod_topic_reply_ban_post, mod_warnings_get, mod_warnings_post, post_report_post,
};
use crate::plugin_handlers::{
    activity_board_detail_get, activity_export_csv_get, activity_page_get, bookmarks_list_get,
    bookmarks_toggle_post, who_online_get,
};
use crate::pm_handlers::{
    message_add_participant_post, message_archive_post, message_labels_post, message_leave_post,
    message_reply_post, message_report_post, message_thread_get, messages_list_get,
    messages_new_get, messages_new_post, pm_label_create_post,
};
use crate::poll_handlers::poll_vote_post;
use crate::security_headers::security_headers_middleware;
use crate::settings_handlers::{
    settings_account_get, settings_account_post, settings_preferences_get,
    settings_preferences_post, settings_profile_get, settings_profile_post, settings_root_get,
    settings_sessions_get, settings_sessions_post,
};
use crate::social_handlers::{
    board_watch_post, notifications_get, notifications_read_post, topic_watch_post,
    user_ignore_toggle_post, user_unignore_post, watched_get,
};
use crate::state::AppState;
use crate::unread_handlers::{
    mark_read_post, topic_mark_unread_post, topic_unread_jump_get, unread_get, unread_replies_get,
};
use crate::v14_handlers::{
    admin_announcement_create_post, admin_announcement_delete_post, admin_announcement_toggle_post,
    admin_announcements_get, admin_board_template_post, search_save_post, search_saved_delete_post,
    topic_auto_lock_post,
};
use crate::v15_handlers::{
    admin_board_ratings_post, admin_gif_delete_post, admin_gif_upload_post,
    admin_user_clear_ip_allowlist_post, gif_asset_get, gif_search_api_get, topic_rate_post,
};
use crate::v156_handlers::{
    admin_purge_external_image_post, external_image_get, mod_board_bulk_topics_post,
    post_edit_data_get,
};
use crate::v159_admin_handlers::{
    admin_create_qa_post, admin_db_analyze_post, admin_delete_board_post,
    admin_delete_category_post, admin_delete_group_post, admin_delete_profile_post,
    admin_delete_qa_post, admin_delete_reaction_post, admin_permissions_matrix_board_post,
    admin_permissions_matrix_global_post, admin_prune_jobs_post, admin_prune_orphan_blobs_post,
    admin_purge_embed_post, admin_remove_board_moderator_post, admin_retry_dead_jobs_post,
    admin_schedule_run_now_post, admin_schedule_update_post, admin_test_smtp_post,
    admin_test_storage_post, admin_toggle_reaction_post, admin_update_announcement_post,
    admin_update_category_post, admin_update_group_post, admin_update_prefix_post,
    admin_update_profile_post, admin_update_qa_post, admin_user_force_logout_post,
    admin_user_reset_password_post, admin_user_secondary_groups_post,
};
use crate::wave2_handlers::{
    account_export_download_get, account_export_request_post, admin_reaction_upsert_post,
    admin_smiley_pack_upload_post, command_palette_api_get, mod_staff_note_create_post,
    mod_staff_note_delete_post, reaction_toggle_post, smiley_asset_get, sse_events_get,
};

pub fn build_router(state: AppState) -> Router {
    let app_routes = Router::new()
        .route("/", get(board_index_get))
        .route("/boards/{id_and_slug}", get(board_view_get))
        .route(
            "/boards/{board_id}/new-topic",
            get(new_topic_get).post(new_topic_post),
        )
        .route("/topics/{id_and_slug}", get(topic_view_get))
        .route("/topics/{topic_id}/unread", get(topic_unread_jump_get))
        .route(
            "/topics/{topic_id}/mark-unread",
            post(topic_mark_unread_post),
        )
        .route(
            "/topics/{topic_id}/posts/after/{last_post_id}",
            get(topic_posts_after_get),
        )
        .route("/topics/{topic_id}/reply", get(reply_get).post(reply_post))
        .route(
            "/topics/{topic_id}/threadmarks",
            post(threadmark_upsert_post),
        )
        .route(
            "/topics/{topic_id}/threadmarks/{post_id}/delete",
            post(threadmark_delete_post),
        )
        .route("/topics/{topic_id}/solution", post(topic_solution_post))
        .route("/topics/{topic_id}/slow-mode", post(topic_slow_mode_post))
        .route("/topics/{topic_id}/auto-lock", post(topic_auto_lock_post))
        .route("/topics/{topic_id}/tags", post(topic_tags_update_post))
        .route("/tags/{slug}", get(tag_topics_get))
        .route("/posts/{post_id}", get(post_permalink_get))
        .route("/posts/{post_id}/fragment", get(post_fragment_get))
        .route(
            "/posts/{post_id}/edit",
            get(edit_post_get).post(edit_post_post),
        )
        .route("/posts/{post_id}/edit-data", get(post_edit_data_get))
        .route("/posts/{post_id}/revisions", get(post_revisions_get))
        .route("/posts/{post_id}/quote", get(post_quote_get))
        .route("/composer/preview", post(composer_preview_post))
        .route(
            "/composer/drafts",
            post(draft_save_post).delete(draft_delete),
        )
        .route("/composer/attachments", post(attachment_upload_post))
        .route(
            "/composer/attachments/{id}",
            delete(attachment_draft_delete),
        )
        .route("/attachments/{id}", get(attachment_download_by_id_get))
        .route(
            "/attachments/{id}/{filename}",
            get(attachment_download_with_name_get),
        )
        .route("/avatars/{user_id}", get(avatar_get))
        .route("/media/external/{url_hash}", get(external_image_get))
        .route(
            "/media/embeds/{url_hash}",
            get(crate::v156_handlers::embed_thumbnail_get),
        )
        .route(
            "/robots.txt",
            get(crate::v159_pages_seo_handlers::robots_txt_get),
        )
        .route(
            "/sitemap.xml",
            get(crate::v159_pages_seo_handlers::sitemap_xml_get),
        )
        .route(
            "/sitemap/topics/{page}",
            get(crate::v159_pages_seo_handlers::sitemap_topics_page_get),
        )
        .route(
            "/pages/{slug}",
            get(crate::v159_pages_seo_handlers::custom_page_get),
        )
        .route(
            "/admin/pages",
            get(crate::v159_pages_seo_handlers::admin_pages_get),
        )
        .route(
            "/admin/pages/create",
            post(crate::v159_pages_seo_handlers::admin_page_create_post),
        )
        .route(
            "/admin/pages/{page_id}/update",
            post(crate::v159_pages_seo_handlers::admin_page_update_post),
        )
        .route(
            "/admin/pages/{page_id}/delete",
            post(crate::v159_pages_seo_handlers::admin_page_delete_post),
        )
        .route(
            "/admin/nav/update",
            post(crate::v159_pages_seo_handlers::admin_nav_update_post),
        )
        // v1.5.9 Phase 4: Strictly opt-in generic OIDC/OAuth2 Login (BP-059)
        .route(
            "/auth/oidc/{slug}/start",
            get(crate::v159_oidc_handlers::oidc_start_get),
        )
        .route(
            "/auth/oidc/{slug}/callback",
            get(crate::v159_oidc_handlers::oidc_callback_get),
        )
        .route(
            "/settings/account/oidc/{id}/unlink",
            post(crate::v159_oidc_handlers::account_oidc_unlink_post),
        )
        .route(
            "/admin/oidc",
            get(crate::v159_oidc_handlers::admin_oidc_get),
        )
        .route(
            "/admin/oidc/toggle",
            post(crate::v159_oidc_handlers::admin_oidc_toggle_global_post),
        )
        .route(
            "/admin/oidc/create",
            post(crate::v159_oidc_handlers::admin_oidc_create_post),
        )
        .route(
            "/admin/oidc/{id}/toggle",
            post(crate::v159_oidc_handlers::admin_oidc_toggle_provider_post),
        )
        .route(
            "/admin/oidc/{id}/delete",
            post(crate::v159_oidc_handlers::admin_oidc_delete_post),
        )
        // v1.5.9 Phase 4: Threadiverse FEP-7888 topic context & Subscribed Federated Boards (BP-060, BP-061)
        .route(
            "/federation/topics/{id}/context",
            get(crate::ecosystem_handlers::federation_topic_context_get),
        )
        .route(
            "/admin/federation/subscriptions/create",
            post(crate::ecosystem_handlers::admin_federation_sub_create_post),
        )
        .route(
            "/admin/federation/subscriptions/{sub_id}/delete",
            post(crate::ecosystem_handlers::admin_federation_sub_delete_post),
        )
        .route("/unread", get(unread_get))
        .route("/unread/replies", get(unread_replies_get))
        .route("/mark-read", post(mark_read_post))
        .route("/topics/{id}/rate", post(topic_rate_post))
        .route("/assets/gifs/{filename}", get(gif_asset_get))
        .route("/api/gifs/search", get(gif_search_api_get))
        .route("/recent", get(recent_get))
        .route("/search", get(search_get))
        .route("/search/save", post(search_save_post))
        .route("/search/saved/{id}/delete", post(search_saved_delete_post))
        .route("/members", get(members_get))
        .route("/users/{id_and_slug}", get(profile_get))
        .route("/login", get(login_get).post(login_post))
        .route("/logout", post(logout_post))
        .route("/2fa", get(two_factor_get).post(two_factor_post))
        .route(
            "/auth/passkeys/register/start",
            post(passkey_register_start_post),
        )
        .route(
            "/auth/passkeys/register/finish",
            post(passkey_register_finish_post),
        )
        .route("/auth/passkeys/{id}/delete", post(passkey_delete_post))
        .route("/auth/passkeys/login/start", post(passkey_login_start_post))
        .route(
            "/auth/passkeys/login/finish",
            post(passkey_login_finish_post),
        )
        .route(
            "/admin/boards/{board_id}/solutions",
            post(admin_board_solutions_post),
        )
        .route(
            "/admin/boards/{board_id}/ratings",
            post(admin_board_ratings_post),
        )
        .route(
            "/admin/boards/{board_id}/template",
            post(admin_board_template_post),
        )
        .route("/admin/announcements", get(admin_announcements_get))
        .route(
            "/admin/announcements/create",
            post(admin_announcement_create_post),
        )
        .route(
            "/admin/announcements/{id}/toggle",
            post(admin_announcement_toggle_post),
        )
        .route(
            "/admin/announcements/{id}/delete",
            post(admin_announcement_delete_post),
        )
        .route(
            "/settings/account/2fa-setup",
            get(totp_setup_get).post(totp_setup_post),
        )
        .route("/settings", get(settings_root_get))
        .route(
            "/settings/account",
            get(settings_account_get).post(settings_account_post),
        )
        .route(
            "/settings/account/export",
            post(account_export_request_post),
        )
        .route(
            "/settings/account/export/{id}",
            get(account_export_download_get),
        )
        .route(
            "/settings/profile",
            get(settings_profile_get).post(settings_profile_post),
        )
        .route(
            "/settings/preferences",
            get(settings_preferences_get).post(settings_preferences_post),
        )
        .route(
            "/settings/sessions",
            get(settings_sessions_get).post(settings_sessions_post),
        )
        .route("/messages", get(messages_list_get))
        .route(
            "/messages/new",
            get(messages_new_get).post(messages_new_post),
        )
        .route("/messages/labels", post(pm_label_create_post))
        .route(
            "/messages/{id}",
            get(message_thread_get).post(message_reply_post),
        )
        .route(
            "/messages/{id}/after/{last_msg_id}",
            get(pm_messages_after_get),
        )
        .route(
            "/messages/{id}/participants",
            post(message_add_participant_post),
        )
        .route("/messages/{id}/archive", post(message_archive_post))
        .route(
            "/messages/{id}/star",
            post(crate::pm_handlers::message_star_post),
        )
        .route(
            "/messages/{id}/pin",
            post(crate::pm_handlers::message_pin_post),
        )
        .route(
            "/messages/{id}/lock",
            post(crate::pm_handlers::message_lock_post),
        )
        .route("/messages/{id}/leave", post(message_leave_post))
        .route("/messages/{id}/labels", post(message_labels_post))
        .route("/messages/{id}/report", post(message_report_post))
        .route("/polls/{id}/vote", post(poll_vote_post))
        .route("/users/{id}/ignore", post(user_ignore_toggle_post))
        .route("/users/{id}/unignore", post(user_unignore_post))
        .route("/topics/{id}/watch", post(topic_watch_post))
        .route("/boards/{id}/watch", post(board_watch_post))
        .route("/watched", get(watched_get))
        .route("/notifications", get(notifications_get))
        .route("/notifications/read", post(notifications_read_post))
        .route("/feed", get(global_feed_get))
        .route("/boards/{id}/feed", get(board_feed_get))
        .route("/topics/{id}/feed", get(topic_feed_get))
        .route("/posts/{id}/report", post(post_report_post))
        .route("/mod", get(mod_dashboard_get))
        .route("/mod/approval", get(mod_approval_get))
        .route(
            "/mod/approval/users/{user_id}/{decision}",
            post(mod_approval_user_post),
        )
        .route("/mod/reports", get(mod_reports_get))
        .route("/mod/reports/{id}", get(mod_report_detail_get))
        .route("/mod/reports/{id}/comment", post(mod_report_comment_post))
        .route("/mod/reports/{id}/status", post(mod_report_status_post))
        .route(
            "/mod/warnings",
            get(mod_warnings_get).post(mod_warnings_post),
        )
        .route("/mod/bans", get(mod_bans_get).post(mod_bans_post))
        .route("/mod/bans/{id}/delete", post(mod_ban_delete_post))
        .route("/mod/audit", get(mod_audit_get))
        .route("/mod/notes", post(mod_staff_note_create_post))
        .route("/mod/notes/{id}/delete", post(mod_staff_note_delete_post))
        .route(
            "/mod/topics/{id}/reply-bans",
            post(mod_topic_reply_ban_post),
        )
        .route(
            "/mod/boards/{board_id}/bulk-topics",
            post(mod_board_bulk_topics_post),
        )
        .route("/mod/topics/{id}/{action}", post(mod_topic_action_post))
        .route("/mod/posts/{id}/{action}", post(mod_post_action_post))
        .route("/register", get(register_get).post(register_post))
        .route("/verify-email", get(verify_email_get))
        .route(
            "/password-reset",
            get(password_reset_get).post(password_reset_post),
        )
        .route("/password-reset/confirm", post(password_reset_confirm_post))
        .route("/admin", get(admin_dashboard_get))
        .route(
            "/admin/features",
            get(admin_features_get).post(admin_features_post),
        )
        .route(
            "/admin/settings",
            get(admin_settings_get).post(admin_settings_post),
        )
        .route("/admin/federation/block", post(admin_federation_block_post))
        .route(
            "/admin/federation/unblock",
            post(admin_federation_unblock_post),
        )
        .route("/admin/boards", get(admin_boards_get))
        .route("/admin/categories", post(admin_create_category_post))
        .route(
            "/admin/categories/{id}/update",
            post(admin_update_category_post),
        )
        .route(
            "/admin/categories/{id}/delete",
            post(admin_delete_category_post),
        )
        .route("/admin/boards/create", post(admin_create_board_post))
        .route("/admin/boards/{id}/update", post(admin_update_board_post))
        .route("/admin/boards/{id}/delete", post(admin_delete_board_post))
        .route(
            "/admin/boards/{id}/moderators",
            post(admin_board_moderators_post),
        )
        .route(
            "/admin/boards/{id}/moderators/remove",
            post(admin_remove_board_moderator_post),
        )
        .route(
            "/admin/boards/{id}/prefixes",
            post(admin_board_prefixes_post),
        )
        .route("/admin/permissions", get(admin_permissions_get))
        .route("/admin/groups", post(admin_create_group_post))
        .route("/admin/groups/{id}/update", post(admin_update_group_post))
        .route("/admin/groups/{id}/delete", post(admin_delete_group_post))
        .route("/admin/profiles", post(admin_create_profile_post))
        .route(
            "/admin/profiles/{id}/update",
            post(admin_update_profile_post),
        )
        .route(
            "/admin/profiles/{id}/delete",
            post(admin_delete_profile_post),
        )
        .route(
            "/admin/permissions/global",
            post(admin_global_permission_post),
        )
        .route(
            "/admin/permissions/board",
            post(admin_board_permission_post),
        )
        .route(
            "/admin/permissions/matrix/global",
            post(admin_permissions_matrix_global_post),
        )
        .route(
            "/admin/permissions/matrix/board",
            post(admin_permissions_matrix_board_post),
        )
        .route("/admin/users", get(admin_users_get))
        .route("/admin/users/create", post(admin_create_user_post))
        .route("/admin/users/{id}/update", post(admin_update_user_post))
        .route(
            "/admin/users/{id}/secondary-groups",
            post(admin_user_secondary_groups_post),
        )
        .route(
            "/admin/users/{id}/force-logout",
            post(admin_user_force_logout_post),
        )
        .route(
            "/admin/users/{id}/reset-password",
            post(admin_user_reset_password_post),
        )
        .route(
            "/admin/users/{id}/reset-2fa",
            post(admin_reset_user_2fa_post),
        )
        .route(
            "/admin/users/{id}/clear-ip-allowlist",
            post(admin_user_clear_ip_allowlist_post),
        )
        .route("/admin/invites", post(admin_create_invite_post))
        .route("/admin/invites/{id}/revoke", post(admin_revoke_invite_post))
        .route("/admin/fields", get(admin_fields_get))
        .route("/admin/fields/create", post(admin_create_field_post))
        .route("/admin/fields/{id}/delete", post(admin_delete_field_post))
        .route("/admin/prefixes", post(admin_create_prefix_post))
        .route(
            "/admin/prefixes/{id}/update",
            post(admin_update_prefix_post),
        )
        .route(
            "/admin/prefixes/{id}/delete",
            post(admin_delete_prefix_post),
        )
        .route(
            "/admin/reactions/{key}/toggle",
            post(admin_toggle_reaction_post),
        )
        .route(
            "/admin/reactions/{key}/delete",
            post(admin_delete_reaction_post),
        )
        .route(
            "/admin/announcements/{id}/update",
            post(admin_update_announcement_post),
        )
        .route("/admin/qa/create", post(admin_create_qa_post))
        .route("/admin/qa/{id}/update", post(admin_update_qa_post))
        .route("/admin/qa/{id}/delete", post(admin_delete_qa_post))
        .route(
            "/admin/maintenance/schedule/{task_key}",
            post(admin_schedule_update_post),
        )
        .route(
            "/admin/maintenance/schedule/{task_key}/run",
            post(admin_schedule_run_now_post),
        )
        .route(
            "/admin/maintenance/test-storage",
            post(admin_test_storage_post),
        )
        .route("/admin/maintenance/test-smtp", post(admin_test_smtp_post))
        .route(
            "/admin/maintenance/jobs/retry-dead",
            post(admin_retry_dead_jobs_post),
        )
        .route("/admin/maintenance/jobs/prune", post(admin_prune_jobs_post))
        .route("/admin/maintenance/db-analyze", post(admin_db_analyze_post))
        .route(
            "/admin/maintenance/purge-embed",
            post(admin_purge_embed_post),
        )
        .route(
            "/admin/maintenance/prune-orphan-blobs",
            post(admin_prune_orphan_blobs_post),
        )
        .route("/admin/smileys", post(admin_create_smiley_post))
        .route("/admin/smileys/pack", post(admin_smiley_pack_upload_post))
        .route("/admin/smileys/{id}/delete", post(admin_delete_smiley_post))
        .route("/admin/gifs/upload", post(admin_gif_upload_post))
        .route("/admin/gifs/{id}/delete", post(admin_gif_delete_post))
        .route("/admin/reactions", post(admin_reaction_upsert_post))
        .route("/admin/themes", get(admin_themes_get))
        .route("/admin/themes/settings", post(admin_themes_settings_post))
        .route("/admin/themes/reload", post(admin_themes_reload_post))
        .route(
            "/admin/themes/board-override",
            post(admin_themes_board_override_post),
        )
        .route("/admin/plugins", get(admin_plugins_get))
        // Optional Plugin Ecosystem — Phase 1 (`PLG-001`, `PLG-002`, `PLG-006`)
        .route(
            "/admin/plugins/rss-importer",
            get(crate::plugin_ecosystem_handlers::admin_rss_importer_get),
        )
        .route(
            "/admin/plugins/rss-importer/feeds/create",
            post(crate::plugin_ecosystem_handlers::admin_rss_feed_create_post),
        )
        .route(
            "/admin/plugins/rss-importer/feeds/{id}/toggle",
            post(crate::plugin_ecosystem_handlers::admin_rss_feed_toggle_post),
        )
        .route(
            "/admin/plugins/rss-importer/feeds/{id}/delete",
            post(crate::plugin_ecosystem_handlers::admin_rss_feed_delete_post),
        )
        .route(
            "/admin/plugins/rss-importer/feeds/{id}/poll",
            post(crate::plugin_ecosystem_handlers::admin_rss_feed_poll_now_post),
        )
        .route(
            "/admin/plugins/bluesky",
            get(crate::plugin_ecosystem_handlers::admin_bluesky_get),
        )
        .route(
            "/admin/plugins/bluesky/config/save",
            post(crate::plugin_ecosystem_handlers::admin_bluesky_config_post),
        )
        .route(
            "/admin/plugins/sponsors",
            get(crate::plugin_ecosystem_handlers::admin_sponsors_get),
        )
        .route(
            "/admin/plugins/sponsors/banners/create",
            post(crate::plugin_ecosystem_handlers::admin_sponsor_create_post),
        )
        .route(
            "/admin/plugins/sponsors/banners/{id}/toggle",
            post(crate::plugin_ecosystem_handlers::admin_sponsor_toggle_post),
        )
        .route(
            "/admin/plugins/sponsors/banners/{id}/delete",
            post(crate::plugin_ecosystem_handlers::admin_sponsor_delete_post),
        )
        .route(
            "/admin/plugins/sponsors/banners/{id}/reset",
            post(crate::plugin_ecosystem_handlers::admin_sponsor_reset_post),
        )
        .route(
            "/plugins/sponsors/go/{id}",
            get(crate::plugin_ecosystem_handlers::sponsor_click_redirect_get),
        )
        .route(
            "/plugins/sponsors/media/{id}",
            get(crate::plugin_ecosystem_handlers::sponsor_media_get),
        )
        // Optional Plugin Ecosystem — Phase 2 (`PLG-003` Classifieds, `PLG-004` Downloads)
        .route(
            "/plugins/classifieds",
            get(crate::plugin_verticals_handlers::classifieds_directory_get),
        )
        .route(
            "/plugins/classifieds/topics/{topic_id}/status",
            post(crate::plugin_verticals_handlers::classified_status_post),
        )
        .route(
            "/admin/plugins/classifieds",
            get(crate::plugin_verticals_handlers::admin_classifieds_get),
        )
        .route(
            "/admin/plugins/classifieds/boards/update",
            post(crate::plugin_verticals_handlers::admin_classifieds_board_update_post),
        )
        .route(
            "/plugins/downloads",
            get(crate::plugin_verticals_handlers::downloads_index_get),
        )
        .route(
            "/plugins/downloads/new",
            get(crate::plugin_verticals_handlers::downloads_new_get)
                .post(crate::plugin_verticals_handlers::downloads_new_post),
        )
        .route(
            "/plugins/downloads/screenshots/{sid}",
            get(crate::plugin_verticals_handlers::downloads_screenshot_get),
        )
        .route(
            "/plugins/downloads/{id}",
            get(crate::plugin_verticals_handlers::downloads_detail_get),
        )
        .route(
            "/plugins/downloads/{id}/versions",
            post(crate::plugin_verticals_handlers::downloads_add_version_post),
        )
        .route(
            "/plugins/downloads/{id}/screenshots",
            post(crate::plugin_verticals_handlers::downloads_add_screenshot_post),
        )
        .route(
            "/plugins/downloads/{id}/delete",
            post(crate::plugin_verticals_handlers::downloads_delete_post),
        )
        .route(
            "/plugins/downloads/{id}/versions/{vid}/download",
            get(crate::plugin_verticals_handlers::downloads_file_get),
        )
        .route(
            "/admin/plugins/downloads",
            get(crate::plugin_verticals_handlers::admin_downloads_get),
        )
        .route(
            "/admin/plugins/downloads/categories/create",
            post(crate::plugin_verticals_handlers::admin_downloads_category_create_post),
        )
        .route(
            "/admin/plugins/downloads/categories/{id}/delete",
            post(crate::plugin_verticals_handlers::admin_downloads_category_delete_post),
        )
        // Optional Plugin Ecosystem — Phase 3 (`PLG-005` Media Gallery & Member Albums)
        .route(
            "/plugins/gallery",
            get(crate::plugin_gallery_handlers::gallery_index_get),
        )
        .route(
            "/plugins/gallery/albums",
            post(crate::plugin_gallery_handlers::gallery_create_album_post),
        )
        .route(
            "/plugins/gallery/albums/{id}",
            get(crate::plugin_gallery_handlers::gallery_album_detail_get),
        )
        .route(
            "/plugins/gallery/albums/{id}/upload",
            post(crate::plugin_gallery_handlers::gallery_album_upload_post),
        )
        .route(
            "/plugins/gallery/albums/{id}/delete",
            post(crate::plugin_gallery_handlers::gallery_album_delete_post),
        )
        .route(
            "/plugins/gallery/items/{id}/image",
            get(crate::plugin_gallery_handlers::gallery_item_image_get),
        )
        .route(
            "/plugins/gallery/items/{id}/delete",
            post(crate::plugin_gallery_handlers::gallery_item_delete_post),
        )
        .route(
            "/admin/plugins/gallery",
            get(crate::plugin_gallery_handlers::admin_gallery_get),
        )
        .route(
            "/admin/plugins/registry/config",
            post(admin_registry_config_post),
        )
        .route(
            "/admin/plugins/registry/install",
            post(admin_registry_install_post),
        )
        .route("/admin/plugins/{id}/toggle", post(admin_plugin_toggle_post))
        .route(
            "/admin/plugins/{id}/settings",
            post(admin_plugin_settings_post),
        )
        .route(
            "/admin/plugins/{id}/{action}",
            post(admin_wasm_plugin_action_post),
        )
        .route("/admin/webhooks", get(admin_webhooks_get))
        .route("/admin/webhooks/create", post(admin_webhook_create_post))
        .route(
            "/admin/webhooks/{id}/{action}",
            post(admin_webhook_action_post),
        )
        .route("/admin/maintenance", get(admin_maintenance_get))
        .route("/admin/maintenance/run", post(admin_maintenance_run_post))
        .route(
            "/admin/maintenance/purge-external-image",
            post(admin_purge_external_image_post),
        )
        .route("/who", get(who_online_get))
        .route("/plugins/activity", get(activity_page_get))
        .route(
            "/plugins/activity/boards/{board_id}",
            get(activity_board_detail_get),
        )
        .route("/plugins/activity/export.csv", get(activity_export_csv_get))
        .route("/plugins/bookmarks", get(bookmarks_list_get))
        .route("/plugins/bookmarks/toggle", post(bookmarks_toggle_post))
        .route("/plugins/reactions/toggle", post(reaction_toggle_post))
        .route("/events/stream", get(sse_events_get))
        .route("/api/live/catchup", get(live_catchup_get))
        .route("/api/presence/panel", get(presence_panel_get))
        .route("/api/palette", get(command_palette_api_get))
        .route("/api/users/suggest", get(user_mention_suggest_get))
        .route("/.well-known/webfinger", get(webfinger_get))
        .route("/.well-known/nodeinfo", get(nodeinfo_well_known_get))
        .route("/federation/nodeinfo/2.1", get(nodeinfo_v21_get))
        .route("/federation/actor", get(federation_site_actor_get))
        .route("/federation/inbox", post(federation_site_inbox_post))
        .route("/federation/boards/{id}", get(federation_board_actor_get))
        .route(
            "/federation/boards/{id}/outbox",
            get(federation_board_outbox_get),
        )
        .route(
            "/federation/boards/{id}/followers",
            get(federation_board_followers_get),
        )
        .route(
            "/federation/boards/{id}/inbox",
            post(federation_board_inbox_post),
        )
        .route("/federation/posts/{id}", get(federation_post_object_get))
        .route("/healthz", get(healthz_handler))
        .route("/readyz", get(readyz_handler))
        .route("/assets/smileys/{filename}", get(smiley_asset_get))
        .route("/assets/{*path}", get(core_asset_handler))
        .route(
            "/themes/{theme_id}/assets/{*path}",
            get(theme_asset_handler),
        );

    let app_routes = if state.dev_switcher_enabled {
        app_routes.route("/__dev/switch-user", post(dev_switch_user_post))
    } else {
        app_routes
    };

    let root_router = if state.urls.base_path.is_empty() {
        app_routes
    } else {
        let base = state.urls.base_path.clone();
        let trailing_root = format!("{base}/");
        Router::new()
            .route(&trailing_root, get(board_index_get))
            .nest(&base, app_routes)
            // Keep root health/readiness & well-known discovery endpoints reachable when nested.
            .route("/.well-known/webfinger", get(webfinger_get))
            .route("/.well-known/nodeinfo", get(nodeinfo_well_known_get))
            .route("/healthz", get(healthz_handler))
            .route("/readyz", get(readyz_handler))
    };

    let limit_bytes = state.config.server.max_request_body_bytes.max(1024);

    // Note: `.layer(...)` wraps outside-in from bottom to top, so security_headers runs BEFORE
    // session_and_guard_middleware, which runs BEFORE legacy_smf_redirect_middleware
    // (preserving Layer-1 PrivateForumGuard without leaking slugs on legacy URLs).
    root_router
        .layer(middleware::from_fn_with_state(
            state.clone(),
            legacy_smf_redirect_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            session_and_guard_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            metrics_counting_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_headers_middleware,
        ))
        .layer(DefaultBodyLimit::max(limit_bytes))
        .layer(RequestBodyLimitLayer::new(limit_bytes))
        .layer(CompressionLayer::new())
        .layer(TraceLayer::new_for_http())
        .layer(PropagateRequestIdLayer::x_request_id())
        .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
        .with_state(state)
}

async fn healthz_handler() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}

async fn readyz_handler(State(state): State<AppState>) -> Response {
    if state.shutting_down.load(Ordering::Relaxed) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "status": "unavailable" })),
        )
            .into_response();
    }

    let check = tokio::time::timeout(
        Duration::from_secs(2),
        sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&state.pool),
    )
    .await;

    match check {
        Ok(Ok(_)) => (
            StatusCode::OK,
            Json(serde_json::json!({ "status": "ready" })),
        )
            .into_response(),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "status": "unavailable" })),
        )
            .into_response(),
    }
}

async fn core_asset_handler(
    State(state): State<AppState>,
    Path(path): Path<String>,
) -> Result<Response, WebError> {
    serve_theme_asset(&state, "default", &path)
}

async fn theme_asset_handler(
    State(state): State<AppState>,
    Path((theme_id, path)): Path<(String, String)>,
) -> Result<Response, WebError> {
    serve_theme_asset(&state, &theme_id, &path)
}

fn serve_theme_asset(
    state: &AppState,
    theme_id: &str,
    rel_path: &str,
) -> Result<Response, WebError> {
    let themes = state.themes.load();
    match themes.read_asset(theme_id, rel_path) {
        Ok(Some((bytes, content_type))) => {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=3600"),
            );
            Ok((StatusCode::OK, headers, bytes).into_response())
        }
        Ok(None) => Err(WebError::NotFound("asset not found".to_string())),
        Err(e) => Err(WebError::BadRequest(e.to_string())),
    }
}
