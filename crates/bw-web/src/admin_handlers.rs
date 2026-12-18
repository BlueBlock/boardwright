//! Admin Panel handlers (`/admin/*`) strictly enforcing `is_admin = true` and `default` theme isolation.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Redirect, Response};
use bw_core::password::{Argon2Config, hash_password, verify_password};
use bw_core::rbac::{PermissionEvaluator, PermissionScope, ViewerIdentity};
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, GroupId, PasswordScheme, UserId,
};
use bw_db::admin::AdminRepo;
use bw_db::federation::FederationRepo;
use bw_db::forum::ForumRepo;
use bw_db::jobs::JobsRepo;
use bw_db::moderation::AuditRepo;
use bw_db::plugins::{InstalledPluginRepo, PluginKvRepo};
use bw_db::profile::ProfileRepo;
use bw_db::settings::SettingsRepo;
use bw_db::social::PrefixRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_db::wave2::ProbationPolicy;
use bw_db::webhooks::WebhookRepo;
use bw_plugins::activity::ActivityRepo;
use bw_plugins::reactions::ReactionsRepo;
use bw_plugins::wasm::scan_disk_wasm_plugins;
use serde::Deserialize;
use sqlx::types::ipnetwork::IpNetwork;
use zeroize::Zeroizing;

use crate::auth_middleware::{AuthContext, AuthenticatedSession, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::ecosystem_handlers::load_registry_preview;
use crate::error::WebError;
use crate::forum_handlers::{SiteChrome, fmt_time, load_viewer_context};
use crate::security_headers::CspNonce;
use crate::state::AppState;
use crate::themes::{ThemeResolutionInput, ThemeViewMeta};
use crate::url::slugify;

const CORE_GLOBAL_PERMS: &[&str] = &[
    "search.use",
    "members.view",
    "profiles.view",
    "pm.use",
    "pm.add_participants",
    "mod.access",
    "mod.reports",
    "mod.issue_warnings",
    "mod.manage_bans",
    "mod.audit_view",
];

const CORE_BOARD_PERMS: &[&str] = &[
    "board.view",
    "topic.create",
    "topic.create_poll",
    "post.reply",
    "post.edit_own",
    "post.delete_own",
    "post.view_revisions",
    "post.bypass_approval",
    "topic.lock_own",
    "attachment.view_inline",
    "attachment.download",
    "attachment.upload",
    "poll.vote",
    "post.report",
    "mod.approve_posts",
    "mod.edit_any",
    "mod.delete_any",
    "mod.lock_any",
    "mod.sticky",
    "mod.move",
    "mod.split_merge",
    "mod.reply_ban",
    "mod.reply_locked",
    "mod.view_ips",
];

#[derive(Debug, Deserialize)]
pub struct CsrfOnlyForm {
    pub _csrf: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AdminSettingsForm {
    pub _csrf: Option<String>,
    pub site_name: String,
    pub allow_guest_access: Option<String>,
    pub hide_stats_from_guests: Option<String>,
    pub registration_mode: String,
    pub default_post_format: String,
    pub allow_format_choice: Option<String>,
    pub edit_grace_seconds: i64,
    pub topics_per_page: i32,
    pub posts_per_page: i32,
    pub deletion_mode: String,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub probation_post_threshold: Option<i32>,
    pub probation_block_links: Option<String>,
    pub federation_settings_present: Option<String>,
    pub federation_enabled: Option<String>,
    pub federation_allow_remote_replies: Option<String>,
    pub federation_moderate_remote_replies: Option<String>,
    pub feature_subscribed_boards: Option<String>,
    pub presence_settings_present: Option<String>,
    pub guest_display_mode: Option<String>,
    pub guest_display_spider_label: Option<String>,
    pub guest_display_unknown_label: Option<String>,
    pub activity_track_guests: Option<String>,
    pub activity_show_registers: Option<String>,
    pub gif_settings_present: Option<String>,
    pub gif_provider: Option<String>,
    pub gif_api_key: Option<String>,
    pub mirror_settings_present: Option<String>,
    pub mirror_external_images: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub mirror_max_mb: Option<i64>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub mirror_storage_budget_mb: Option<i64>,
    pub mirror_blocked_domains: Option<String>,
    // v1.5.9 settings sections (BP-047 / BP-050 / BP-052 / BP-053 / BP-055)
    pub maintenance_settings_present: Option<String>,
    pub maintenance_mode: Option<String>,
    pub maintenance_message: Option<String>,
    pub upload_settings_present: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub upload_max_mb: Option<i32>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub upload_max_per_post: Option<i32>,
    pub upload_allowed_extensions: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub upload_avatar_max_kb: Option<i32>,
    pub upload_video_enabled: Option<String>,
    pub upload_audio_enabled: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub upload_video_max_mb: Option<i32>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub upload_audio_max_mb: Option<i32>,
    pub antispam_settings_present: Option<String>,
    pub blocked_email_domains: Option<String>,
    pub embeds_settings_present: Option<String>,
    pub embeds_mode: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub embeds_thumbnail_budget_mb: Option<i64>,
    pub embeds_allowed_providers: Option<String>,
    pub embeds_allow_social_iframes: Option<String>,
    pub seo_settings_present: Option<String>,
    pub seo_robots_txt: Option<String>,
    pub retention_settings_present: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub jobs_completed_retention_days: Option<i32>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub jobs_dead_retention_days: Option<i32>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub notifications_read_retention_days: Option<i32>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub recycle_bin_retention_days: Option<i32>,
}

#[derive(Debug, Deserialize)]
pub struct CreateCategoryForm {
    pub _csrf: Option<String>,
    pub name: String,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub sort_order: Option<i32>,
}

#[derive(Debug, Deserialize)]
pub struct CreateBoardForm {
    pub _csrf: Option<String>,
    pub category_id: i64,
    pub parent_board_id: Option<String>,
    pub permission_profile_id: i64,
    pub name: String,
    pub description: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub sort_order: Option<i32>,
    pub count_posts: Option<String>,
    pub redirect_url: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateBoardForm {
    pub _csrf: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub category_id: Option<i64>,
    pub parent_board_id: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub permission_profile_id: i64,
    pub sort_order: i32,
    pub count_posts: Option<String>,
    pub require_prefix: Option<String>,
    pub is_recycle_bin: Option<String>,
    pub redirect_url: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct BoardModForm {
    pub _csrf: Option<String>,
    pub action: Option<String>,
    pub username: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub user_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct CreateGroupForm {
    pub _csrf: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub badge_color: Option<String>,
    pub is_staff: Option<String>,
    pub is_admin: Option<String>,
    pub require_2fa: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateProfileForm {
    pub _csrf: Option<String>,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct GlobalPermForm {
    pub _csrf: Option<String>,
    pub group_id: i64,
    pub permission_key: String,
    pub effect: String,
}

#[derive(Debug, Deserialize)]
pub struct BoardPermForm {
    pub _csrf: Option<String>,
    pub profile_id: i64,
    pub group_id: i64,
    pub permission_key: String,
    pub effect: String,
}

#[derive(Debug, Deserialize)]
pub struct AdminUserQuery {
    pub q: Option<String>,
    pub filter: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub page: Option<i64>,
    pub notice: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AdminCreateUserForm {
    pub _csrf: Option<String>,
    pub username: String,
    pub display_name: String,
    pub email: String,
    pub password: String,
    pub primary_group_id: i64,
    pub is_bot: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AdminUpdateUserForm {
    pub _csrf: Option<String>,
    pub display_name: Option<String>,
    pub status: String,
    pub primary_group_id: i64,
    pub is_bot_present: Option<String>,
    pub is_bot: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AdminCreateInviteForm {
    pub _csrf: Option<String>,
    pub assign_group_id: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub max_uses: Option<i32>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub expires_days: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct CreateFieldForm {
    pub _csrf: Option<String>,
    pub slug: String,
    pub name: String,
    pub description: Option<String>,
    pub field_type: String,
    pub editable_by: String,
    pub show_on_profile: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreatePrefixForm {
    pub _csrf: Option<String>,
    pub name: String,
    pub badge_color: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub sort_order: Option<i32>,
}

#[derive(Debug, Deserialize)]
pub struct CreateSmileyForm {
    pub _csrf: Option<String>,
    pub code: String,
    pub filename: String,
    pub description: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    pub sort_order: Option<i32>,
}

#[derive(Debug, Deserialize)]
pub struct ThemeSettingsForm {
    pub _csrf: Option<String>,
    pub theme_default_id: String,
    pub theme_default_color_scheme: String,
    pub theme_allow_user_selection: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct BoardThemeOverrideForm {
    pub _csrf: Option<String>,
    pub board_id: i64,
    pub override_theme_id: String,
    pub lock_override_theme: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PluginSettingsForm {
    pub _csrf: Option<String>,
    pub fetch_metadata: Option<String>,
    pub x_fallback_enabled: Option<String>,
}

#[allow(clippy::large_enum_variant)]
enum AdminGate<'a> {
    Authorized(AuthenticatedSession, ThemeViewMeta, &'a ()),
    Redirect(Response),
}

static UNIT: () = ();

fn require_admin(
    state: &AppState,
    auth: &AuthContext,
    params: Option<&HashMap<String, String>>,
    site_default_scheme: &str,
) -> Result<AdminGate<'static>, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(AdminGate::Redirect(
            Redirect::to(&state.urls.url_for("/login")).into_response(),
        ));
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Admin permission required.".to_string(),
        ));
    }
    let themes = state.themes.load();
    // Always enforce `is_admin_route: true` so `/admin/*` isolates to built-in `default` theme.
    let mut resolved = themes.resolve_theme(&ThemeResolutionInput {
        is_admin_route: true,
        viewer_is_admin: true,
        preview_theme: params.and_then(|p| p.get("preview_theme").map(String::as_str)),
        preview_scheme: params.and_then(|p| p.get("preview_scheme").map(String::as_str)),
        board_override_theme: Some("retro-bbs"),
        board_lock_override: true,
        user_theme: sess.user.theme_id.as_deref(),
        user_color_scheme: sess.user.color_scheme.as_deref(),
        allow_user_selection: true,
        site_default_theme: "default",
        site_default_scheme,
    });
    state.attach_dev_switcher(&mut resolved, Some(auth));
    Ok(AdminGate::Authorized(sess.clone(), resolved, &UNIT))
}

fn require_admin_post(auth: &AuthContext) -> Result<&AuthenticatedSession, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Admin permission required.".to_string(),
        ));
    }
    Ok(sess)
}

pub async fn admin_dashboard_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let (sess, theme, _) = match require_admin(
        &state,
        &auth,
        Some(&params),
        &ctx.settings.theme_default_color_scheme,
    )? {
        AdminGate::Authorized(s, t, u) => (s, t, u),
        AdminGate::Redirect(r) => return Ok(r),
    };

    let (counts, action_needed, db_health, recent_audit) = tokio::try_join!(
        AdminRepo::dashboard_counts(&state.pool),
        bw_db::v159_admin::AdminControlRepo::load_action_needed(&state.pool),
        bw_db::v159_admin::AdminControlRepo::load_db_health(&state.pool),
        bw_db::v159_admin::AdminControlRepo::list_recent_audit_entries(&state.pool, 10),
    )?;
    let themes_count = state.themes.load().list_themes().len();
    let storage_backend = if state
        .config
        .storage
        .s3
        .as_ref()
        .is_some_and(|s| !s.bucket.trim().is_empty())
    {
        "S3 / R2"
    } else {
        "Local Disk"
    };
    let audit_vm: Vec<serde_json::Value> = recent_audit
        .into_iter()
        .map(|a| {
            serde_json::json!({
                "id": a.id,
                "actor": a.actor_name_snapshot,
                "action": a.action,
                "target_type": a.target_type,
                "target_id": a.target_id,
                "created_label": fmt_time(a.created_at).1,
            })
        })
        .collect();
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/admin_dashboard.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Admin Overview".to_string() },
            "theme": theme,
            "page_title": "Admin Dashboard",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "counts": {
                "users": counts.total_users,
                "topics": counts.total_topics,
                "posts": counts.total_posts,
                "boards": counts.total_boards,
                "categories": counts.total_categories,
                "open_reports": counts.open_reports,
                "themes": themes_count,
                "plugins": state.plugins.plugins().len(),
            },
            "action_needed": {
                "pending_users": action_needed.pending_users,
                "open_reports": action_needed.open_reports,
                "unapproved_items": action_needed.unapproved_items,
                "dead_jobs": action_needed.dead_jobs,
                "quarantined_plugins": action_needed.quarantined_plugins,
            },
            "system_health": {
                "version": env!("CARGO_PKG_VERSION"),
                "pg_version": db_health.pg_version,
                "db_size_label": crate::forum_handlers::human_size(db_health.total_bytes),
                "storage_backend": storage_backend,
                "smtp_enabled": state.config.smtp.enabled,
                "sse_active": state.sse_active_subscribers.load(Ordering::Relaxed),
                "maintenance_mode": ctx.settings.maintenance_mode,
            },
            "recent_audit": audit_vm,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_settings_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let (sess, theme, _) = match require_admin(
        &state,
        &auth,
        Some(&params),
        &ctx.settings.theme_default_color_scheme,
    )? {
        AdminGate::Authorized(s, t, u) => (s, t, u),
        AdminGate::Redirect(r) => return Ok(r),
    };

    let probation = ProbationPolicy::load(&state.pool).await?;
    let federation_enabled = FederationRepo::is_enabled(&state.pool).await?;
    let federation_allow_remote = FederationRepo::allow_remote_replies(&state.pool).await?;
    let federation_moderate_remote = FederationRepo::moderate_remote_replies(&state.pool).await?;
    let federation_followers = FederationRepo::count_followers(&state.pool, None).await?;
    let federation_blocks = FederationRepo::list_domain_blocks(&state.pool).await?;
    let federation_subs = FederationRepo::list_board_subscriptions(&state.pool)
        .await
        .unwrap_or_default();
    let (_, all_boards_for_subs) = ForumRepo::list_categories_and_boards(&state.pool)
        .await
        .unwrap_or_default();
    let boards_sub_vm: Vec<serde_json::Value> = all_boards_for_subs
        .into_iter()
        .map(|b| serde_json::json!({ "id": b.id, "name": b.name }))
        .collect();
    let qa_challenges = bw_db::v159_admin::AdminControlRepo::list_qa_challenges(&state.pool)
        .await
        .unwrap_or_default();
    let qa_vm: Vec<serde_json::Value> = qa_challenges
        .into_iter()
        .map(|q| {
            serde_json::json!({
                "id": q.id,
                "question": q.question,
                "accepted_answers": q.accepted_answers,
                "is_active": q.is_active,
            })
        })
        .collect();
    let (gif_provider, gif_api_key) = crate::v15_handlers::load_external_gif_config(&state).await;
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/admin_settings.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name.clone(), tagline: "Site Settings".to_string() },
            "theme": theme,
            "page_title": "Site Settings",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "settings": ctx.settings,
            "qa_challenges": qa_vm,
            "gif_picker": {
                "provider": gif_provider,
                "has_api_key": !gif_api_key.is_empty(),
            },
            "mirror_media": {
                "mode": ctx.settings.mirror_external_images.as_str(),
                "max_mb": (ctx.settings.mirror_max_bytes / (1024 * 1024)).max(1),
                "storage_budget_mb": ctx.settings.mirror_storage_budget_mb,
                "blocked_domains": ctx.settings.mirror_blocked_domains,
            },
            "probation": {
                "post_threshold": probation.post_threshold,
                "links_only": probation.links_only,
            },
            "federation": {
                "enabled": federation_enabled,
                "allow_remote_replies": federation_allow_remote,
                "moderate_remote_replies": federation_moderate_remote,
                "subscribed_boards_enabled": ctx.settings.feature_subscribed_boards,
                "followers": federation_followers,
                "domain_blocks": federation_blocks,
                "subscriptions": federation_subs,
            },
            "all_boards": boards_sub_vm,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_settings_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<AdminSettingsForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let uid = Some(sess.user.user_id());
    let allow_guest = form.allow_guest_access.is_some();
    SettingsRepo::set_raw(
        &state.pool,
        "site.name",
        serde_json::json!(form.site_name.trim()),
        uid,
    )
    .await?;
    SettingsRepo::set_raw(
        &state.pool,
        "site.allow_guest_access",
        serde_json::json!(allow_guest),
        uid,
    )
    .await?;
    SettingsRepo::set_raw(
        &state.pool,
        "site.hide_stats_from_guests",
        serde_json::json!(form.hide_stats_from_guests.is_some()),
        uid,
    )
    .await?;
    SettingsRepo::set_raw(
        &state.pool,
        "registration.mode",
        serde_json::json!(form.registration_mode),
        uid,
    )
    .await?;
    SettingsRepo::set_raw(
        &state.pool,
        "content.default_post_format",
        serde_json::json!(form.default_post_format),
        uid,
    )
    .await?;
    SettingsRepo::set_raw(
        &state.pool,
        "content.allow_format_choice",
        serde_json::json!(form.allow_format_choice.is_some()),
        uid,
    )
    .await?;
    SettingsRepo::set_raw(
        &state.pool,
        "content.edit_grace_seconds",
        serde_json::json!(form.edit_grace_seconds.max(0)),
        uid,
    )
    .await?;
    SettingsRepo::set_raw(
        &state.pool,
        "pagination.topics_per_page",
        serde_json::json!(form.topics_per_page.clamp(5, 100)),
        uid,
    )
    .await?;
    SettingsRepo::set_raw(
        &state.pool,
        "pagination.posts_per_page",
        serde_json::json!(form.posts_per_page.clamp(5, 100)),
        uid,
    )
    .await?;
    SettingsRepo::set_raw(
        &state.pool,
        "mod.deletion_mode",
        serde_json::json!(form.deletion_mode),
        uid,
    )
    .await?;
    if let Some(thresh) = form.probation_post_threshold {
        SettingsRepo::set_raw(
            &state.pool,
            "security.probation_post_threshold",
            serde_json::json!(thresh.clamp(0, 100)),
            uid,
        )
        .await?;
        SettingsRepo::set_raw(
            &state.pool,
            "security.probation_block_links",
            serde_json::json!(form.probation_block_links.is_some()),
            uid,
        )
        .await?;
    }
    if form.federation_settings_present.is_some() {
        SettingsRepo::set_raw(
            &state.pool,
            "federation.enabled",
            serde_json::json!(form.federation_enabled.is_some()),
            uid,
        )
        .await?;
        SettingsRepo::set_raw(
            &state.pool,
            "federation.allow_remote_replies",
            serde_json::json!(form.federation_allow_remote_replies.is_some()),
            uid,
        )
        .await?;
        SettingsRepo::set_raw(
            &state.pool,
            "federation.moderate_remote_replies",
            serde_json::json!(form.federation_moderate_remote_replies.is_some()),
            uid,
        )
        .await?;
        SettingsRepo::set_raw(
            &state.pool,
            "feature.subscribed_boards",
            serde_json::json!(form.feature_subscribed_boards.is_some()),
            uid,
        )
        .await?;
    }
    if form.presence_settings_present.is_some() {
        let mode = match form.guest_display_mode.as_deref() {
            Some("label") => "label",
            _ => "hide",
        };
        let spider_lbl = form
            .guest_display_spider_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Spiders");
        let unknown_lbl = form
            .guest_display_unknown_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Guests");
        SettingsRepo::set_raw(
            &state.pool,
            "presence.guest_display_mode",
            serde_json::json!(mode),
            uid,
        )
        .await?;
        SettingsRepo::set_raw(
            &state.pool,
            "presence.spider_label",
            serde_json::json!(spider_lbl),
            uid,
        )
        .await?;
        SettingsRepo::set_raw(
            &state.pool,
            "presence.unknown_label",
            serde_json::json!(unknown_lbl),
            uid,
        )
        .await?;
        SettingsRepo::set_raw(
            &state.pool,
            "activity.track_guests",
            serde_json::json!(form.activity_track_guests.is_some()),
            uid,
        )
        .await?;
        SettingsRepo::set_raw(
            &state.pool,
            "activity.show_registers",
            serde_json::json!(form.activity_show_registers.is_some()),
            uid,
        )
        .await?;
    }
    if form.gif_settings_present.is_some() {
        let provider = match form
            .gif_provider
            .as_deref()
            .map(str::trim)
            .unwrap_or("none")
            .to_ascii_lowercase()
            .as_str()
        {
            "giphy" => "giphy",
            "tenor" => "tenor",
            _ => "none",
        };
        SettingsRepo::set_raw(
            &state.pool,
            "composer.gif_provider",
            serde_json::json!(provider),
            uid,
        )
        .await?;
        if let Some(raw_key) = form.gif_api_key.as_deref() {
            let trimmed = raw_key.trim();
            if !trimmed.is_empty() {
                SettingsRepo::set_raw(
                    &state.pool,
                    "composer.gif_api_key",
                    serde_json::json!(trimmed),
                    uid,
                )
                .await?;
            } else if provider == "none" {
                SettingsRepo::set_raw(
                    &state.pool,
                    "composer.gif_api_key",
                    serde_json::json!(""),
                    uid,
                )
                .await?;
            }
        }
    }
    if form.mirror_settings_present.is_some() {
        let mode = bw_db::settings::MirrorExternalImagesMode::parse(
            form.mirror_external_images.as_deref().unwrap_or("off"),
        );
        SettingsRepo::set_raw(
            &state.pool,
            "media.mirror_external_images",
            serde_json::json!(mode.as_str()),
            uid,
        )
        .await?;
        if let Some(max_mb) = form.mirror_max_mb {
            let max_bytes = max_mb.clamp(1, 50) * 1024 * 1024;
            SettingsRepo::set_raw(
                &state.pool,
                "media.mirror_max_bytes",
                serde_json::json!(max_bytes),
                uid,
            )
            .await?;
        }
        if let Some(budget_mb) = form.mirror_storage_budget_mb {
            SettingsRepo::set_raw(
                &state.pool,
                "media.mirror_storage_budget_mb",
                serde_json::json!(budget_mb.clamp(16, 102_400)),
                uid,
            )
            .await?;
        }
        if let Some(ref domains) = form.mirror_blocked_domains {
            SettingsRepo::set_raw(
                &state.pool,
                "media.mirror_blocked_domains",
                serde_json::json!(domains.trim()),
                uid,
            )
            .await?;
        }
    }
    if form.maintenance_settings_present.is_some() {
        SettingsRepo::set_raw(
            &state.pool,
            "site.maintenance_mode",
            serde_json::json!(form.maintenance_mode.is_some()),
            uid,
        )
        .await?;
        if let Some(ref msg) = form.maintenance_message {
            SettingsRepo::set_raw(
                &state.pool,
                "site.maintenance_message",
                serde_json::json!(msg.trim()),
                uid,
            )
            .await?;
        }
    }
    if form.upload_settings_present.is_some() {
        if let Some(v) = form.upload_max_mb {
            SettingsRepo::set_raw(
                &state.pool,
                "uploads.max_mb",
                serde_json::json!(v.clamp(1, 250)),
                uid,
            )
            .await?;
        }
        if let Some(v) = form.upload_max_per_post {
            SettingsRepo::set_raw(
                &state.pool,
                "uploads.max_per_post",
                serde_json::json!(v.clamp(1, 50)),
                uid,
            )
            .await?;
        }
        if let Some(ref exts) = form.upload_allowed_extensions {
            SettingsRepo::set_raw(
                &state.pool,
                "uploads.allowed_extensions",
                serde_json::json!(exts.trim().to_ascii_lowercase()),
                uid,
            )
            .await?;
        }
        if let Some(v) = form.upload_avatar_max_kb {
            SettingsRepo::set_raw(
                &state.pool,
                "uploads.avatar_max_kb",
                serde_json::json!(v.clamp(64, 16_384)),
                uid,
            )
            .await?;
        }
        SettingsRepo::set_raw(
            &state.pool,
            "uploads.video_enabled",
            serde_json::json!(form.upload_video_enabled.is_some()),
            uid,
        )
        .await?;
        SettingsRepo::set_raw(
            &state.pool,
            "uploads.audio_enabled",
            serde_json::json!(form.upload_audio_enabled.is_some()),
            uid,
        )
        .await?;
        if let Some(v) = form.upload_video_max_mb {
            SettingsRepo::set_raw(
                &state.pool,
                "uploads.video_max_mb",
                serde_json::json!(v.clamp(1, 500)),
                uid,
            )
            .await?;
        }
        if let Some(v) = form.upload_audio_max_mb {
            SettingsRepo::set_raw(
                &state.pool,
                "uploads.audio_max_mb",
                serde_json::json!(v.clamp(1, 200)),
                uid,
            )
            .await?;
        }
    }
    if form.antispam_settings_present.is_some()
        && let Some(ref domains) = form.blocked_email_domains
    {
        SettingsRepo::set_raw(
            &state.pool,
            "registration.blocked_email_domains",
            serde_json::json!(domains.trim()),
            uid,
        )
        .await?;
    }
    if form.embeds_settings_present.is_some() {
        let mode = match form
            .embeds_mode
            .as_deref()
            .unwrap_or("cached_thumbnails")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "text_only" => "text_only",
            "offline" => "offline",
            _ => "cached_thumbnails",
        };
        SettingsRepo::set_raw(
            &state.pool,
            "plugin.embeds.mode",
            serde_json::json!(mode),
            uid,
        )
        .await?;
        if let Some(v) = form.embeds_thumbnail_budget_mb {
            SettingsRepo::set_raw(
                &state.pool,
                "plugin.embeds.thumbnail_budget_mb",
                serde_json::json!(v.clamp(16, 10_240)),
                uid,
            )
            .await?;
        }
        if let Some(ref provs) = form.embeds_allowed_providers {
            SettingsRepo::set_raw(
                &state.pool,
                "plugin.embeds.allowed_providers",
                serde_json::json!(provs.trim().to_ascii_lowercase()),
                uid,
            )
            .await?;
        }
        SettingsRepo::set_raw(
            &state.pool,
            "plugin.embeds.allow_social_iframes",
            serde_json::json!(form.embeds_allow_social_iframes.is_some()),
            uid,
        )
        .await?;
    }
    if form.seo_settings_present.is_some()
        && let Some(ref robots) = form.seo_robots_txt
    {
        SettingsRepo::set_raw(
            &state.pool,
            "seo.robots_txt",
            serde_json::json!(robots.trim()),
            uid,
        )
        .await?;
    }
    if form.retention_settings_present.is_some() {
        if let Some(v) = form.jobs_completed_retention_days {
            SettingsRepo::set_raw(
                &state.pool,
                "maintenance.jobs_completed_retention_days",
                serde_json::json!(v.clamp(1, 365)),
                uid,
            )
            .await?;
        }
        if let Some(v) = form.jobs_dead_retention_days {
            SettingsRepo::set_raw(
                &state.pool,
                "maintenance.jobs_dead_retention_days",
                serde_json::json!(v.clamp(1, 365)),
                uid,
            )
            .await?;
        }
        if let Some(v) = form.notifications_read_retention_days {
            SettingsRepo::set_raw(
                &state.pool,
                "maintenance.notifications_read_retention_days",
                serde_json::json!(v.clamp(7, 3650)),
                uid,
            )
            .await?;
        }
        if let Some(v) = form.recycle_bin_retention_days {
            SettingsRepo::set_raw(
                &state.pool,
                "maintenance.recycle_bin_retention_days",
                serde_json::json!(v.clamp(7, 3650)),
                uid,
            )
            .await?;
        }
    }

    state
        .allow_guest_access
        .store(allow_guest, Ordering::Relaxed);
    state.invalidate_metadata_cache();

    AuditRepo::record(
        &state.pool,
        uid,
        &sess.user.display_name,
        "admin.settings.update",
        "settings",
        None,
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "allow_guest_access": allow_guest }),
    )
    .await?;

    Ok(Redirect::to(&state.urls.url_for("/admin/settings")).into_response())
}

pub async fn admin_boards_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let (sess, theme, _) = match require_admin(
        &state,
        &auth,
        Some(&params),
        &ctx.settings.theme_default_color_scheme,
    )? {
        AdminGate::Authorized(s, t, u) => (s, t, u),
        AdminGate::Redirect(r) => return Ok(r),
    };

    let ((cats, boards), profiles, board_mods, all_prefixes, board_prefix_map) = tokio::try_join!(
        ForumRepo::list_categories_and_boards(&state.pool),
        AdminRepo::list_permission_profiles(&state.pool),
        AdminRepo::list_board_moderators(&state.pool),
        PrefixRepo::list_all_prefixes(&state.pool),
        bw_db::v159_admin::AdminControlRepo::list_board_prefix_map(&state.pool),
    )?;

    let cats_vm: Vec<serde_json::Value> = cats
        .into_iter()
        .map(|c| serde_json::json!({ "id": c.id, "name": c.name, "sort_order": c.sort_order }))
        .collect();
    let extra_rows: Vec<(i64, bool, bool, String)> = sqlx::query_as(
        "SELECT id, enable_solutions, enable_topic_ratings, topic_template FROM boards",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(bw_db::error::DbError::from)?;
    let sol_map: HashMap<i64, bool> = extra_rows.iter().map(|(id, s, _, _)| (*id, *s)).collect();
    let rate_map: HashMap<i64, bool> = extra_rows.iter().map(|(id, _, r, _)| (*id, *r)).collect();
    let tpl_map: HashMap<i64, String> = extra_rows
        .into_iter()
        .map(|(id, _, _, t)| (id, t))
        .collect();
    let mut mods_by_board: HashMap<i64, Vec<serde_json::Value>> = HashMap::new();
    for m in &board_mods {
        mods_by_board
            .entry(m.board_id)
            .or_default()
            .push(serde_json::json!({
                "user_id": m.user_id,
                "username": m.username,
                "display_name": m.display_name,
            }));
    }

    let boards_vm: Vec<serde_json::Value> = boards
        .into_iter()
        .map(|b| {
            let assigned_prefixes = board_prefix_map.get(&b.id).cloned().unwrap_or_default();
            let b_mods = mods_by_board.remove(&b.id).unwrap_or_default();
            serde_json::json!({
                "id": b.id,
                "category_id": b.category_id,
                "parent_board_id": b.parent_board_id,
                "permission_profile_id": b.permission_profile_id,
                "name": b.name,
                "description": b.description,
                "sort_order": b.sort_order,
                "count_posts": b.count_posts,
                "require_prefix": b.require_prefix,
                "is_recycle_bin": b.is_recycle_bin,
                "redirect_url": b.redirect_url.unwrap_or_default(),
                "enable_solutions": sol_map.get(&b.id).copied().unwrap_or(false),
                "enable_topic_ratings": rate_map.get(&b.id).copied().unwrap_or(false),
                "topic_template": tpl_map.get(&b.id).cloned().unwrap_or_default(),
                "assigned_prefix_ids": assigned_prefixes,
                "moderators": b_mods,
            })
        })
        .collect();
    let prof_vm: Vec<serde_json::Value> = profiles
        .into_iter()
        .map(|p| serde_json::json!({ "id": p.id, "name": p.name }))
        .collect();
    let mods_vm: Vec<serde_json::Value> = board_mods
        .into_iter()
        .map(|m| {
            serde_json::json!({
                "board_id": m.board_id,
                "user_id": m.user_id,
                "username": m.username,
                "display_name": m.display_name,
            })
        })
        .collect();
    let pref_vm: Vec<serde_json::Value> = all_prefixes
        .into_iter()
        .map(|p| serde_json::json!({ "id": p.id, "name": p.name }))
        .collect();

    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/admin_boards.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Categories & Boards".to_string() },
            "theme": theme,
            "page_title": "Categories & Boards",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "categories": cats_vm,
            "boards": boards_vm,
            "profiles": prof_vm,
            "board_mods": mods_vm,
            "prefixes": pref_vm,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_create_category_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<CreateCategoryForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let name = form.name.trim();
    if name.is_empty() {
        return Err(WebError::BadRequest("Category name required.".to_string()));
    }
    let cat = ForumRepo::create_category(
        &state.pool,
        name,
        &slugify(name),
        form.sort_order.unwrap_or(0),
    )
    .await?;
    state.invalidate_metadata_cache();
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.category.create",
        "category",
        Some(cat.id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "name": cat.name }),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/boards")).into_response())
}

pub async fn admin_create_board_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<CreateBoardForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let name = form.name.trim();
    if name.is_empty() {
        return Err(WebError::BadRequest("Board name required.".to_string()));
    }
    let parent_bid = form
        .parent_board_id
        .as_deref()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|&v| v > 0)
        .map(BoardId);
    let board_id = bw_db::v159_admin::AdminControlRepo::create_board_full(
        &state.pool,
        CategoryId(form.category_id),
        parent_bid,
        form.permission_profile_id,
        name,
        &slugify(name),
        form.description.as_deref().unwrap_or(""),
        form.sort_order.unwrap_or(0),
        form.count_posts.is_some(),
        form.redirect_url.as_deref(),
    )
    .await?;
    state.invalidate_metadata_cache();
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.board.create",
        "board",
        Some(board_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "name": name }),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/boards")).into_response())
}

pub async fn admin_update_board_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(board_id): Path<i64>,
    axum::Form(form): axum::Form<UpdateBoardForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let existing = ForumRepo::get_board(&state.pool, BoardId(board_id))
        .await?
        .ok_or_else(|| WebError::NotFound("Board not found.".to_string()))?;
    let cat_id = form.category_id.unwrap_or(existing.category_id);
    let parent_bid = match form.parent_board_id.as_deref() {
        Some(raw) => raw
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|&v| v > 0)
            .map(BoardId),
        None => existing.parent_board_id.map(BoardId),
    };
    bw_db::v159_admin::AdminControlRepo::update_board_full(
        &state.pool,
        BoardId(board_id),
        CategoryId(cat_id),
        parent_bid,
        form.permission_profile_id,
        &form.name,
        form.description.as_deref().unwrap_or(""),
        form.sort_order,
        form.count_posts.is_some(),
        form.require_prefix.is_some(),
        form.is_recycle_bin.is_some(),
        form.redirect_url.as_deref(),
    )
    .await?;
    state.invalidate_metadata_cache();
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.board.update",
        "board",
        Some(board_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "name": form.name }),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/boards")).into_response())
}

pub async fn admin_board_moderators_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(board_id): Path<i64>,
    axum::Form(form): axum::Form<BoardModForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    if form.action.as_deref() == Some("remove")
        && let Some(uid) = form.user_id
    {
        AdminRepo::remove_board_moderator(&state.pool, BoardId(board_id), UserId(uid)).await?;
    } else if let Some(uname) = form
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some(u) = UserRepo::find_by_username_ci(&state.pool, uname).await? else {
            return Err(WebError::NotFound("User not found".to_string()));
        };
        AdminRepo::add_board_moderator(&state.pool, BoardId(board_id), u.user_id()).await?;
    }
    state.invalidate_metadata_cache();
    Ok(Redirect::to(&state.urls.url_for("/admin/boards")).into_response())
}

pub async fn admin_board_prefixes_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(board_id): Path<i64>,
    body: Bytes,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    let mut csrf: Option<String> = None;
    let mut prefix_ids = Vec::new();
    for (k, v) in url::form_urlencoded::parse(&body) {
        if k == "_csrf" {
            csrf = Some(v.into_owned());
        } else if k == "prefix_id"
            && let Ok(pid) = v.parse::<i64>()
        {
            prefix_ids.push(pid);
        }
    }
    verify_csrf(&state, &headers, sess, csrf.as_deref())?;
    PrefixRepo::set_board_prefixes(&state.pool, BoardId(board_id), &prefix_ids).await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/boards")).into_response())
}

pub async fn admin_permissions_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let (sess, theme, _) = match require_admin(
        &state,
        &auth,
        Some(&params),
        &ctx.settings.theme_default_color_scheme,
    )? {
        AdminGate::Authorized(s, t, u) => (s, t, u),
        AdminGate::Redirect(r) => return Ok(r),
    };

    let (groups, profiles, (_cats, boards)) = tokio::try_join!(
        AdminRepo::list_groups(&state.pool),
        AdminRepo::list_permission_profiles(&state.pool),
        ForumRepo::list_categories_and_boards(&state.pool),
    )?;

    let mut global_keys: Vec<String> = CORE_GLOBAL_PERMS.iter().map(|s| (*s).to_string()).collect();
    let mut board_keys: Vec<String> = CORE_BOARD_PERMS.iter().map(|s| (*s).to_string()).collect();
    for (_pid, perm) in state.plugins.all_permissions() {
        match perm.scope {
            PermissionScope::Global if !global_keys.contains(&perm.key) => {
                global_keys.push(perm.key)
            }
            PermissionScope::Board if !board_keys.contains(&perm.key) => board_keys.push(perm.key),
            _ => {}
        }
    }

    // Optional "Test Effective Permissions" evaluation
    let test_group_id = params
        .get("test_group_id")
        .and_then(|s| s.parse::<i64>().ok());
    let test_board_id = params
        .get("test_board_id")
        .and_then(|s| s.parse::<i64>().ok());
    let preview_results = if let (Some(gid), Some(bid)) = (test_group_id, test_board_id) {
        let eval = PermissionEvaluator::new(&ctx.snapshot);
        let group_meta = groups.iter().find(|g| g.id == gid);
        let synthetic_viewer = if gid == -1 {
            None
        } else {
            Some(ViewerIdentity {
                id: UserId(0),
                status: AccountStatus::Active,
                is_admin: group_meta.is_some_and(|g| g.is_admin),
                is_staff: group_meta.is_some_and(|g| g.is_staff),
                has_full_ban: false,
                has_post_only_ban: false,
                primary_group_id: GroupId(gid),
                effective_group_ids: vec![GroupId(gid)],
                moderated_boards: HashSet::new(),
            })
        };
        let mut rows = Vec::new();
        for k in &global_keys {
            rows.push(serde_json::json!({
                "key": k,
                "scope": "global",
                "allowed": eval.can_global(synthetic_viewer.as_ref(), k),
            }));
        }
        for k in &board_keys {
            rows.push(serde_json::json!({
                "key": k,
                "scope": "board",
                "allowed": eval.can_board(synthetic_viewer.as_ref(), k, BoardId(bid)),
            }));
        }
        Some(rows)
    } else {
        None
    };

    let matrix_profile_id = params
        .get("matrix_profile_id")
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| profiles.first().map(|p| p.id))
        .unwrap_or(1);
    let (global_map, board_map) = tokio::try_join!(
        bw_db::v159_admin::AdminControlRepo::list_global_permission_map(&state.pool),
        bw_db::v159_admin::AdminControlRepo::list_board_permission_map(
            &state.pool,
            matrix_profile_id
        ),
    )?;
    let global_matrix: Vec<serde_json::Value> = global_keys
        .iter()
        .map(|k| {
            let cells: Vec<serde_json::Value> = groups
                .iter()
                .map(|g| {
                    let eff = global_map
                        .get(&(g.id, k.clone()))
                        .map_or("inherit", String::as_str);
                    serde_json::json!({ "group_id": g.id, "effect": eff })
                })
                .collect();
            serde_json::json!({ "key": k, "cells": cells })
        })
        .collect();
    let board_matrix: Vec<serde_json::Value> = board_keys
        .iter()
        .map(|k| {
            let cells: Vec<serde_json::Value> = groups
                .iter()
                .map(|g| {
                    let eff = board_map
                        .get(&(g.id, k.clone()))
                        .map_or("inherit", String::as_str);
                    serde_json::json!({ "group_id": g.id, "effect": eff })
                })
                .collect();
            serde_json::json!({ "key": k, "cells": cells })
        })
        .collect();

    let groups_vm: Vec<serde_json::Value> = groups
        .into_iter()
        .map(|g| {
            serde_json::json!({
                "id": g.id,
                "name": g.name,
                "description": g.description,
                "badge_color": g.badge_color.unwrap_or_default(),
                "min_posts": g.min_posts,
                "sort_order": g.sort_order,
                "is_system": g.is_system,
                "is_staff": g.is_staff,
                "is_admin": g.is_admin,
                "require_2fa": g.require_2fa,
            })
        })
        .collect();
    let prof_vm: Vec<serde_json::Value> = profiles
        .into_iter()
        .map(|p| serde_json::json!({ "id": p.id, "name": p.name, "is_system": p.is_system }))
        .collect();
    let boards_vm: Vec<serde_json::Value> = boards
        .into_iter()
        .map(|b| serde_json::json!({ "id": b.id, "name": b.name }))
        .collect();

    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/admin_permissions.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Groups & Permissions".to_string() },
            "theme": theme,
            "page_title": "Groups & Permissions",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "groups": groups_vm,
            "profiles": prof_vm,
            "boards": boards_vm,
            "global_keys": global_keys,
            "board_keys": board_keys,
            "matrix_profile_id": matrix_profile_id,
            "global_matrix": global_matrix,
            "board_matrix": board_matrix,
            "notice": params.get("notice").cloned(),
            "test_group_id": test_group_id,
            "test_board_id": test_board_id,
            "preview_results": preview_results,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_create_group_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<CreateGroupForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminRepo::create_group(
        &state.pool,
        &form.name,
        form.description.as_deref().unwrap_or(""),
        form.badge_color.as_deref(),
        None,
        form.is_staff.is_some(),
        form.is_admin.is_some(),
        form.require_2fa.is_some(),
        10,
    )
    .await?;
    state.invalidate_metadata_cache();
    Ok(Redirect::to(&state.urls.url_for("/admin/permissions")).into_response())
}

pub async fn admin_create_profile_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<CreateProfileForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminRepo::create_permission_profile(&state.pool, &form.name).await?;
    state.invalidate_metadata_cache();
    Ok(Redirect::to(&state.urls.url_for("/admin/permissions")).into_response())
}

pub async fn admin_global_permission_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<GlobalPermForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminRepo::set_global_permission(
        &state.pool,
        GroupId(form.group_id),
        &form.permission_key,
        &form.effect,
    )
    .await?;
    state.invalidate_metadata_cache();
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.perm.global",
        "group",
        Some(form.group_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "key": form.permission_key, "effect": form.effect }),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/permissions")).into_response())
}

pub async fn admin_board_permission_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<BoardPermForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminRepo::set_board_permission(
        &state.pool,
        form.profile_id,
        GroupId(form.group_id),
        &form.permission_key,
        &form.effect,
    )
    .await?;
    state.invalidate_metadata_cache();
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.perm.board",
        "permission_profile",
        Some(form.profile_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "group_id": form.group_id, "key": form.permission_key, "effect": form.effect }),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/permissions")).into_response())
}

pub async fn admin_users_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<AdminUserQuery>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let (sess, theme, _) = match require_admin(
        &state,
        &auth,
        None,
        &ctx.settings.theme_default_color_scheme,
    )? {
        AdminGate::Authorized(s, t, u) => (s, t, u),
        AdminGate::Redirect(r) => return Ok(r),
    };

    let filter = q
        .filter
        .as_deref()
        .unwrap_or("all")
        .trim()
        .to_ascii_lowercase();
    let page = q.page.unwrap_or(1).max(1);
    let per_page = 50i64;
    let offset = (page - 1) * per_page;

    let ((users, total_users), groups, invites) = tokio::try_join!(
        bw_db::v159_admin::AdminControlRepo::list_users_filtered(
            &state.pool,
            q.q.as_deref(),
            &filter,
            per_page,
            offset
        ),
        AdminRepo::list_groups(&state.pool),
        AdminRepo::list_invite_codes(&state.pool),
    )?;
    let total_pages = ((total_users + per_page - 1) / per_page).max(1);

    let user_ids: Vec<i64> = users.iter().map(|u| u.id).collect();
    let (ip_allow_counts, secondary_map) = tokio::try_join!(
        bw_db::v15::IpAllowlistRepo::count_by_user_ids(&state.pool, &user_ids),
        bw_db::v159_admin::AdminControlRepo::list_secondary_groups_for_users(
            &state.pool,
            &user_ids
        ),
    )?;

    let users_vm: Vec<serde_json::Value> = users
        .into_iter()
        .map(|u| {
            let ip_lock_count = ip_allow_counts.get(&u.id).copied().unwrap_or(0);
            let sec_groups = secondary_map.get(&u.id).cloned().unwrap_or_default();
            serde_json::json!({
                "id": u.id,
                "username": u.username,
                "display_name": u.display_name,
                "email": u.email,
                "status": u.status,
                "primary_group_id": u.primary_group_id,
                "primary_group_name": u.primary_group_name,
                "secondary_group_ids": sec_groups,
                "is_bot": u.is_bot,
                "totp_enabled": u.totp_enabled,
                "passkey_count": u.passkey_count,
                "last_active_label": u.last_active_at.map(|ts| fmt_time(ts).1).unwrap_or_else(|| "Never".to_string()),
                "allowed_ip_count": ip_lock_count,
                "post_count": u.post_count,
                "created_label": fmt_time(u.created_at).1,
            })
        })
        .collect();
    let groups_vm: Vec<serde_json::Value> = groups
        .into_iter()
        .filter(|g| g.id >= 0)
        .map(|g| serde_json::json!({ "id": g.id, "name": g.name }))
        .collect();
    let invites_vm: Vec<serde_json::Value> = invites
        .into_iter()
        .map(|i| {
            serde_json::json!({
                "id": i.id,
                "hint": i.code_hint,
                "creator": i.creator_name,
                "assign_group": i.assign_group_name,
                "uses_count": i.uses_count,
                "max_uses": i.max_uses,
                "revoked": i.revoked_at.is_some(),
                "created_label": fmt_time(i.created_at).1,
            })
        })
        .collect();

    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/admin_users.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Users & Invites".to_string() },
            "theme": theme,
            "page_title": "Users & Invites",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "search_query": q.q.unwrap_or_default(),
            "active_filter": filter,
            "page": page,
            "total_pages": total_pages,
            "total_users": total_users,
            "notice": q.notice,
            "users": users_vm,
            "groups": groups_vm,
            "invites": invites_vm,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_create_user_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<AdminCreateUserForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let pw_zero = Zeroizing::new(form.password);
    let pw_hash = hash_password(&pw_zero, Argon2Config::default())
        .map_err(|e| WebError::BadRequest(e.to_string()))?;
    let user = UserRepo::create_user(
        &state.pool,
        NewUserInput {
            username: form.username.trim().to_string(),
            display_name: form.display_name.trim().to_string(),
            email: form.email.trim().to_string(),
            password_hash: pw_hash,
            password_scheme: PasswordScheme::Argon2id,
            status: AccountStatus::Active,
            primary_group_id: GroupId(form.primary_group_id),
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await?;
    if form.is_bot.is_some() {
        AdminRepo::set_user_is_bot(&state.pool, user.user_id(), true).await?;
    }
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.user.create",
        "user",
        Some(user.id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "username": user.username }),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/users")).into_response())
}

pub async fn admin_update_user_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(user_id): Path<i64>,
    axum::Form(form): axum::Form<AdminUpdateUserForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let is_bot_opt = form
        .is_bot_present
        .as_deref()
        .map(|_| form.is_bot.is_some())
        .or_else(|| form.is_bot.as_deref().map(|_| true));
    AdminRepo::admin_update_user(
        &state.pool,
        UserId(user_id),
        &form.status,
        GroupId(form.primary_group_id),
        &[],
        form.display_name.as_deref(),
        is_bot_opt,
    )
    .await?;
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.user.update",
        "user",
        Some(user_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({
            "display_name": form.display_name,
            "status": form.status,
            "primary_group_id": form.primary_group_id,
            "is_bot": is_bot_opt,
        }),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/users")).into_response())
}

#[derive(Debug, Deserialize)]
pub struct AdminReset2faForm {
    pub _csrf: Option<String>,
    pub admin_password: Option<String>,
}

pub async fn admin_reset_user_2fa_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(user_id): Path<i64>,
    axum::Form(form): axum::Form<AdminReset2faForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    // Spec #2 Section 3.3: require admin password re-verification for emergency 2FA reset.
    let scheme = sess.user.scheme();
    if scheme != PasswordScheme::Disabled {
        let submitted_pw = form.admin_password.as_deref().unwrap_or("");
        if submitted_pw.is_empty() {
            return Err(WebError::Forbidden(
                "Please re-enter your admin password to reset two-factor authentication."
                    .to_string(),
            ));
        }
        let uname = sess.user.username.clone();
        let stored = sess.user.password_hash.clone();
        let pw_zero = Zeroizing::new(submitted_pw.to_string());
        let cfg = state.argon2_config;
        let verified = tokio::task::spawn_blocking(move || {
            verify_password(&uname, &pw_zero, &stored, scheme, cfg)
        })
        .await
        .map_err(|e| WebError::Internal(e.to_string()))?;
        if !verified.valid {
            return Err(WebError::Forbidden(
                "Admin password verification failed.".to_string(),
            ));
        }
    }

    AdminRepo::admin_reset_user_2fa(&state.pool, UserId(user_id)).await?;
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.user.reset_2fa",
        "user",
        Some(user_id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({}),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/users")).into_response())
}

pub async fn admin_create_invite_post(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<AdminCreateInviteForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let assign_gid = form
        .assign_group_id
        .as_deref()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .map(GroupId);
    let (id, raw_code) = AdminRepo::create_invite_code(
        &state.pool,
        sess.user.user_id(),
        assign_gid,
        form.max_uses,
        form.expires_days,
    )
    .await?;
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.invite.create",
        "invite_code",
        Some(id),
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({}),
    )
    .await?;

    let ctx = load_viewer_context(&state, &auth).await?;
    let (_, theme, _) = match require_admin(
        &state,
        &auth,
        None,
        &ctx.settings.theme_default_color_scheme,
    )? {
        AdminGate::Authorized(s, t, u) => (s, t, u),
        AdminGate::Redirect(r) => return Ok(r),
    };
    let ((users, total_users), groups, invites) = tokio::try_join!(
        bw_db::v159_admin::AdminControlRepo::list_users_filtered(&state.pool, None, "all", 50, 0),
        AdminRepo::list_groups(&state.pool),
        AdminRepo::list_invite_codes(&state.pool),
    )?;
    let total_pages = ((total_users + 49) / 50).max(1);
    let user_ids: Vec<i64> = users.iter().map(|u| u.id).collect();
    let (ip_allow_counts, secondary_map) = tokio::try_join!(
        bw_db::v15::IpAllowlistRepo::count_by_user_ids(&state.pool, &user_ids),
        bw_db::v159_admin::AdminControlRepo::list_secondary_groups_for_users(
            &state.pool,
            &user_ids
        ),
    )?;
    let users_vm: Vec<serde_json::Value> = users
        .into_iter()
        .map(|u| {
            let ip_lock_count = ip_allow_counts.get(&u.id).copied().unwrap_or(0);
            let sec_groups = secondary_map.get(&u.id).cloned().unwrap_or_default();
            serde_json::json!({
                "id": u.id,
                "username": u.username,
                "display_name": u.display_name,
                "email": u.email,
                "status": u.status,
                "primary_group_id": u.primary_group_id,
                "primary_group_name": u.primary_group_name,
                "secondary_group_ids": sec_groups,
                "is_bot": u.is_bot,
                "totp_enabled": u.totp_enabled,
                "passkey_count": u.passkey_count,
                "last_active_label": u.last_active_at.map(|ts| fmt_time(ts).1).unwrap_or_else(|| "Never".to_string()),
                "allowed_ip_count": ip_lock_count,
                "post_count": u.post_count,
                "created_label": fmt_time(u.created_at).1,
            })
        })
        .collect();
    let groups_vm: Vec<serde_json::Value> = groups
        .into_iter()
        .filter(|g| g.id >= 0)
        .map(|g| serde_json::json!({ "id": g.id, "name": g.name }))
        .collect();
    let invites_vm: Vec<serde_json::Value> = invites
        .into_iter()
        .map(|i| {
            serde_json::json!({
                "id": i.id, "hint": i.code_hint, "creator": i.creator_name,
                "assign_group": i.assign_group_name, "uses_count": i.uses_count,
                "max_uses": i.max_uses, "revoked": i.revoked_at.is_some(),
                "created_label": fmt_time(i.created_at).1,
            })
        })
        .collect();

    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/admin_users.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Users & Invites".to_string() },
            "theme": theme,
            "page_title": "Users & Invites",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "search_query": "",
            "active_filter": "all",
            "page": 1,
            "total_pages": total_pages,
            "total_users": total_users,
            "notice": Option::<String>::None,
            "created_invite_code": raw_code,
            "users": users_vm,
            "groups": groups_vm,
            "invites": invites_vm,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_revoke_invite_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(invite_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminRepo::revoke_invite_code(&state.pool, invite_id).await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/users")).into_response())
}

pub async fn admin_fields_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let (sess, theme, _) = match require_admin(
        &state,
        &auth,
        Some(&params),
        &ctx.settings.theme_default_color_scheme,
    )? {
        AdminGate::Authorized(s, t, u) => (s, t, u),
        AdminGate::Redirect(r) => return Ok(r),
    };

    let (fields, prefixes, smileys, reaction_types) = tokio::try_join!(
        ProfileRepo::list_fields(&state.pool),
        PrefixRepo::list_all_prefixes(&state.pool),
        AdminRepo::list_smileys(&state.pool),
        ReactionsRepo::list_all_types(&state.pool),
    )?;

    let tid = theme.id.clone();
    let local_gifs = bw_db::v15::LocalGifRepo::list(&state.pool, None, 100).await?;
    let local_gifs_vm: Vec<serde_json::Value> = local_gifs
        .into_iter()
        .map(|g| {
            let fname = g.storage_key.strip_prefix("gifs/").unwrap_or(&g.slug);
            serde_json::json!({
                "id": g.id,
                "slug": g.slug,
                "title": g.title,
                "tags": g.tags,
                "url": state.urls.url_for(&format!("/assets/gifs/{fname}")),
            })
        })
        .collect();
    let html = state.themes.load().render(
        &tid,
        "pages/admin_fields.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Fields, Prefixes & Smileys".to_string() },
            "theme": theme,
            "page_title": "Custom Fields, Prefixes & Smileys",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "fields": fields.into_iter().map(|f| serde_json::json!({
                "id": f.id, "slug": f.slug, "name": f.name, "field_type": f.field_type, "editable_by": f.editable_by
            })).collect::<Vec<_>>(),
            "prefixes": prefixes.into_iter().map(|p| serde_json::json!({
                "id": p.id, "name": p.name, "slug": p.slug, "badge_color": p.badge_color
            })).collect::<Vec<_>>(),
            "smileys": smileys.into_iter().map(|s| serde_json::json!({
                "id": s.id, "code": s.code, "filename": s.filename, "description": s.description
            })).collect::<Vec<_>>(),
            "reaction_types": reaction_types,
            "local_gifs": local_gifs_vm,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_create_field_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<CreateFieldForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    ProfileRepo::create_field(
        &state.pool,
        &form.slug,
        &form.name,
        form.description.as_deref().unwrap_or(""),
        &form.field_type,
        serde_json::json!([]),
        form.show_on_profile.is_some(),
        false,
        &form.editable_by,
        0,
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/fields")).into_response())
}

pub async fn admin_delete_field_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    ProfileRepo::delete_field(&state.pool, id).await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/fields")).into_response())
}

pub async fn admin_create_prefix_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<CreatePrefixForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    PrefixRepo::create_prefix(
        &state.pool,
        &form.name,
        &slugify(&form.name),
        "",
        form.badge_color.as_deref(),
        form.sort_order.unwrap_or(0),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/fields")).into_response())
}

pub async fn admin_delete_prefix_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    PrefixRepo::delete_prefix(&state.pool, id).await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/fields")).into_response())
}

pub async fn admin_create_smiley_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<CreateSmileyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminRepo::create_smiley(
        &state.pool,
        &form.code,
        &form.filename,
        form.description.as_deref().unwrap_or(""),
        form.sort_order.unwrap_or(0),
        true,
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/fields")).into_response())
}

pub async fn admin_delete_smiley_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminRepo::delete_smiley(&state.pool, id).await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/fields")).into_response())
}

pub async fn admin_themes_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let (sess, theme, _) = match require_admin(
        &state,
        &auth,
        Some(&params),
        &ctx.settings.theme_default_color_scheme,
    )? {
        AdminGate::Authorized(s, t, u) => (s, t, u),
        AdminGate::Redirect(r) => return Ok(r),
    };

    let reg = state.themes.load();
    let all_themes = reg.list_themes();
    let mut available_schemes: Vec<String> = all_themes
        .iter()
        .find(|t| t.manifest.id == ctx.settings.theme_default_id)
        .map(|t| t.manifest.color_schemes.clone())
        .unwrap_or_default();
    for t in &all_themes {
        for sc in &t.manifest.color_schemes {
            if !available_schemes.contains(sc) {
                available_schemes.push(sc.clone());
            }
        }
    }
    let themes_vm: Vec<serde_json::Value> = all_themes
        .into_iter()
        .map(|t| {
            serde_json::json!({
                "id": t.manifest.id,
                "name": t.manifest.name,
                "version": t.manifest.version,
                "author": t.manifest.author,
                "extends": t.manifest.extends,
                "schemes": t.manifest.color_schemes,
                "preview_url": state.urls.url_for(&format!("/?preview_theme={}", t.manifest.id)),
            })
        })
        .collect();
    let (_, boards) = ForumRepo::list_categories_and_boards(&state.pool).await?;
    let boards_vm: Vec<serde_json::Value> = boards
        .into_iter()
        .map(|b| {
            serde_json::json!({
                "id": b.id,
                "name": b.name,
                "override_theme_id": b.override_theme_id,
                "lock_override_theme": b.lock_override_theme,
            })
        })
        .collect();

    let tid = theme.id.clone();
    let html = reg.render(
        &tid,
        "pages/admin_themes.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Themes".to_string() },
            "theme": theme,
            "page_title": "Manage Themes",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "installed_themes": themes_vm,
            "available_schemes": available_schemes,
            "boards": boards_vm,
            "site_default_id": ctx.settings.theme_default_id,
            "site_default_scheme": ctx.settings.theme_default_color_scheme,
            "allow_user_selection": ctx.settings.theme_allow_user_selection,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_themes_settings_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<ThemeSettingsForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let uid = Some(sess.user.user_id());
    let selected_id = form.theme_default_id.trim();
    let selected_scheme = form.theme_default_color_scheme.trim();
    let reg = state.themes.load();
    let Some(installed) = reg
        .list_themes()
        .into_iter()
        .find(|t| t.manifest.id == selected_id)
    else {
        return Err(WebError::BadRequest(
            "Selected theme is not installed.".to_string(),
        ));
    };
    if !installed
        .manifest
        .color_schemes
        .iter()
        .any(|s| s == selected_scheme)
    {
        return Err(WebError::BadRequest(format!(
            "Color scheme '{selected_scheme}' is not valid for theme '{selected_id}' (valid: {}).",
            installed.manifest.color_schemes.join(", ")
        )));
    }
    SettingsRepo::set_raw(
        &state.pool,
        "theme.default_id",
        serde_json::json!(selected_id),
        uid,
    )
    .await?;
    SettingsRepo::set_raw(
        &state.pool,
        "theme.default_color_scheme",
        serde_json::json!(selected_scheme),
        uid,
    )
    .await?;
    SettingsRepo::set_raw(
        &state.pool,
        "theme.allow_user_selection",
        serde_json::json!(form.theme_allow_user_selection.is_some()),
        uid,
    )
    .await?;
    state.invalidate_metadata_cache();
    Ok(Redirect::to(&state.urls.url_for("/admin/themes")).into_response())
}

pub async fn admin_themes_reload_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let count = state.reload_themes()?;
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.themes.reload",
        "theme",
        None,
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "reloaded_count": count }),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/themes")).into_response())
}

pub async fn admin_themes_board_override_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<BoardThemeOverrideForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    AdminRepo::update_board_theme_override(
        &state.pool,
        BoardId(form.board_id),
        Some(form.override_theme_id.as_str()),
        form.lock_override_theme.is_some(),
    )
    .await?;
    state.invalidate_metadata_cache();
    Ok(Redirect::to(&state.urls.url_for("/admin/themes")).into_response())
}

pub async fn admin_plugins_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let (sess, theme, _) = match require_admin(
        &state,
        &auth,
        Some(&params),
        &ctx.settings.theme_default_color_scheme,
    )? {
        AdminGate::Authorized(s, t, u) => (s, t, u),
        AdminGate::Redirect(r) => return Ok(r),
    };

    let mut plugins_vm = Vec::new();
    for p in state.plugins.plugins() {
        let m = p.metadata();
        let enabled = state.is_plugin_enabled(m.id).await;
        let config_url = match m.id {
            "rss_importer" => Some(state.urls.url_for("/admin/plugins/rss-importer")),
            "bluesky_crosspost" => Some(state.urls.url_for("/admin/plugins/bluesky")),
            "sponsors" => Some(state.urls.url_for("/admin/plugins/sponsors")),
            "classifieds" => Some(state.urls.url_for("/admin/plugins/classifieds")),
            "downloads" => Some(state.urls.url_for("/admin/plugins/downloads")),
            "gallery" => Some(state.urls.url_for("/admin/plugins/gallery")),
            _ => None,
        };
        plugins_vm.push(serde_json::json!({
            "id": m.id,
            "name": m.name,
            "version": m.version,
            "description": m.description,
            "enabled": enabled,
            "config_url": config_url,
        }));
    }
    let fetch_meta = SettingsRepo::get_raw(&state.pool, "plugin.embeds.fetch_metadata")
        .await?
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let x_fallback = SettingsRepo::get_raw(&state.pool, "plugin.embeds.x_fallback_enabled")
        .await?
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let disk_wasm = scan_disk_wasm_plugins(
        &state.pool,
        &state.config.plugins.plugins_dir,
        None,
        &state.config.plugins.trusted_signing_keys,
    )
    .await;
    let wasm_vm: Vec<serde_json::Value> = disk_wasm
        .into_iter()
        .map(|w| {
            let status = w
                .db_record
                .as_ref()
                .map_or("disabled", |r| r.status.as_str())
                .to_string();
            let quarantine_reason = w
                .db_record
                .as_ref()
                .map(|r| r.quarantine_reason.clone())
                .unwrap_or_default();
            serde_json::json!({
                "id": w.manifest.id,
                "name": w.manifest.name,
                "version": w.manifest.version,
                "description": w.manifest.description,
                "trust_label": w.trust_tier.label(),
                "trust_css": match w.trust_tier {
                    bw_plugins::wasm::TrustTier::VerifiedOfficial => "verified",
                    bw_plugins::wasm::TrustTier::AuthorSigned => "author_signed",
                    bw_plugins::wasm::TrustTier::UnsignedLocal => "unsigned",
                },
                "capabilities": w.manifest.capabilities.join(", "),
                "http_allowlist": w.manifest.http_allowlist.join(", "),
                "status": status,
                "quarantine_reason": quarantine_reason,
            })
        })
        .collect();

    let registry_preview = load_registry_preview(&state).await;
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/admin_plugins.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Plugins".to_string() },
            "theme": theme,
            "page_title": "Manage Plugins",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "plugins": plugins_vm,
            "embeds_fetch_metadata": fetch_meta,
            "embeds_x_fallback_enabled": x_fallback,
            "plugins_dir": state.config.plugins.plugins_dir.display().to_string(),
            "wasm_plugins": wasm_vm,
            "registry": {
                "url": registry_preview.registry_url,
                "trusted_keys_text": registry_preview.trusted_keys_text,
                "verified_algorithms": registry_preview.verified_algorithms.join(", "),
                "error": registry_preview.error,
                "name": registry_preview.index.as_ref().map(|i| i.registry_name.clone()),
                "plugins": registry_preview.index.map(|i| i.plugins).unwrap_or_default(),
            },
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_plugin_toggle_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(plugin_id): Path<String>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    if state.plugins.get(&plugin_id).is_none() {
        return Err(WebError::NotFound("Plugin not found".to_string()));
    }
    let currently_enabled = state.is_plugin_enabled(&plugin_id).await;
    let next_enabled = !currently_enabled;
    SettingsRepo::set_raw(
        &state.pool,
        &format!("plugin.{plugin_id}.enabled"),
        serde_json::json!(next_enabled),
        Some(sess.user.user_id()),
    )
    .await?;
    state.invalidate_metadata_cache();
    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        "admin.plugin.toggle",
        "plugin",
        None,
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "plugin_id": plugin_id, "enabled": next_enabled }),
    )
    .await?;
    Ok(Redirect::to(&state.urls.url_for("/admin/plugins")).into_response())
}

pub async fn admin_plugin_settings_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(plugin_id): Path<String>,
    axum::Form(form): axum::Form<PluginSettingsForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    if plugin_id == "embeds" {
        SettingsRepo::set_raw(
            &state.pool,
            "plugin.embeds.fetch_metadata",
            serde_json::json!(form.fetch_metadata.is_some()),
            Some(sess.user.user_id()),
        )
        .await?;
        SettingsRepo::set_raw(
            &state.pool,
            "plugin.embeds.x_fallback_enabled",
            serde_json::json!(form.x_fallback_enabled.is_some()),
            Some(sess.user.user_id()),
        )
        .await?;
    }
    Ok(Redirect::to(&state.urls.url_for("/admin/plugins")).into_response())
}

pub async fn admin_wasm_plugin_action_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path((plugin_id, action)): Path<(String, String)>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let (settings, _) = state.load_site_metadata().await?;
    if !settings.feature_wasm_plugins {
        return Err(WebError::Forbidden(
            "Sandboxed WASM Plugins feature is disabled under /admin/features.".to_string(),
        ));
    }

    let scanned = scan_disk_wasm_plugins(
        &state.pool,
        &state.config.plugins.plugins_dir,
        None,
        &state.config.plugins.trusted_signing_keys,
    )
    .await;
    let found = scanned.into_iter().find(|w| w.manifest.id == plugin_id);

    match action.as_str() {
        "wasm-enable" => {
            let Some(w) = found else {
                return Err(WebError::NotFound(
                    "WASM plugin not found on disk".to_string(),
                ));
            };
            if w.trust_tier == bw_plugins::wasm::TrustTier::UnsignedLocal
                && !state.config.plugins.allow_unsigned
            {
                return Err(WebError::Forbidden(
                    "Unsigned WASM plugins are disabled by configuration.".to_string(),
                ));
            }
            InstalledPluginRepo::enable_and_pin(
                &state.pool,
                &w.manifest.id,
                &w.manifest.version,
                w.trust_tier.db_source_kind(),
                &w.bundle_sha256,
                &w.manifest.capabilities,
                &w.manifest.http_allowlist,
            )
            .await?;
        }
        "wasm-disable" => {
            InstalledPluginRepo::disable(&state.pool, &plugin_id).await?;
        }
        "wasm-purge" => {
            InstalledPluginRepo::remove(&state.pool, &plugin_id).await?;
            PluginKvRepo::purge_plugin(&state.pool, &plugin_id).await?;
            let dir = state.config.plugins.plugins_dir.join(&plugin_id);
            if dir.is_dir() {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
        _ => return Err(WebError::NotFound("Unknown plugin action".to_string())),
    }

    AuditRepo::record(
        &state.pool,
        Some(sess.user.user_id()),
        &sess.user.display_name,
        &format!("admin.plugin.{action}"),
        "plugin",
        None,
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({ "plugin_id": plugin_id }),
    )
    .await?;

    Ok(Redirect::to(&state.urls.url_for("/admin/plugins")).into_response())
}

#[derive(Debug, Deserialize)]
pub struct CreateWebhookForm {
    pub _csrf: Option<String>,
    pub name: String,
    pub target_url: String,
    pub events: String,
}

pub async fn admin_webhooks_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let (sess, theme, _) = match require_admin(
        &state,
        &auth,
        Some(&params),
        &ctx.settings.theme_default_color_scheme,
    )? {
        AdminGate::Authorized(s, t, u) => (s, t, u),
        AdminGate::Redirect(r) => return Ok(r),
    };

    let (hooks, deliveries) = tokio::try_join!(
        WebhookRepo::list_all(&state.pool),
        WebhookRepo::list_recent_deliveries(&state.pool, 30),
    )?;
    let hooks_vm: Vec<serde_json::Value> = hooks
        .into_iter()
        .map(|h| {
            serde_json::json!({
                "id": h.id,
                "name": h.name,
                "target_url": h.target_url,
                "events_label": h.events.join(", "),
                "is_active": h.is_active,
            })
        })
        .collect();
    let deliv_vm: Vec<serde_json::Value> = deliveries
        .into_iter()
        .map(|d| {
            serde_json::json!({
                "id": d.id,
                "webhook_id": d.webhook_id,
                "event_kind": d.event_kind,
                "status": d.status,
                "response_status": d.response_status,
                "attempts": d.attempts,
                "created_label": fmt_time(d.created_at).1,
            })
        })
        .collect();

    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/admin_webhooks.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Webhooks".to_string() },
            "theme": theme,
            "page_title": "Outgoing Webhooks",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "webhooks": hooks_vm,
            "deliveries": deliv_vm,
            "revealed_secret": params.get("secret").cloned(),
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_webhook_create_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<CreateWebhookForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let (settings, _) = state.load_site_metadata().await?;
    if !settings.feature_webhooks {
        return Err(WebError::Forbidden(
            "Outgoing Webhooks feature is disabled under /admin/features.".to_string(),
        ));
    }

    let name = form.name.trim();
    let target_url = form.target_url.trim();
    let events: Vec<String> = form
        .events
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if name.is_empty() || target_url.is_empty() || events.is_empty() {
        return Err(WebError::BadRequest(
            "Name, target URL, and at least one event are required.".to_string(),
        ));
    }

    let key = crate::webhooks::webhook_crypto_key(&state);
    let (_rec, secret) = WebhookRepo::create(
        &state.pool,
        &key,
        name,
        target_url,
        &events,
        Some(sess.user.user_id()),
    )
    .await?;

    Ok(Redirect::to(&format!(
        "{}?secret={secret}",
        state.urls.url_for("/admin/webhooks")
    ))
    .into_response())
}

pub async fn admin_webhook_action_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path((webhook_id, action)): Path<(i64, String)>,
    axum::Form(form): axum::Form<CsrfOnlyForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let Some(hook) = WebhookRepo::get(&state.pool, webhook_id).await? else {
        return Err(WebError::NotFound("Webhook not found".to_string()));
    };

    match action.as_str() {
        "toggle" => {
            WebhookRepo::set_active(&state.pool, hook.id, !hook.is_active).await?;
        }
        "delete" => {
            WebhookRepo::delete(&state.pool, hook.id).await?;
        }
        "rotate" => {
            let key = crate::webhooks::webhook_crypto_key(&state);
            let new_sec = WebhookRepo::rotate_secret(&state.pool, &key, hook.id).await?;
            return Ok(Redirect::to(&format!(
                "{}?secret={new_sec}",
                state.urls.url_for("/admin/webhooks")
            ))
            .into_response());
        }
        "ping" => {
            let delivery_id = uuid::Uuid::new_v4().to_string();
            let envelope = serde_json::json!({
                "id": delivery_id,
                "event": "webhook.ping",
                "occurred_at": chrono::Utc::now().to_rfc3339(),
                "forum": { "url": state.urls.public_url },
                "data": { "webhook_id": hook.id, "triggered_by": sess.user.username },
            });
            let _ = crate::webhooks::dispatch_webhook_delivery(
                &state,
                hook.id,
                &delivery_id,
                "webhook.ping",
                &envelope,
                1,
            )
            .await;
        }
        _ => return Err(WebError::NotFound("Unknown webhook action".to_string())),
    }

    Ok(Redirect::to(&state.urls.url_for("/admin/webhooks")).into_response())
}

#[derive(Debug, Deserialize)]
pub struct MaintenanceRunForm {
    pub _csrf: Option<String>,
    pub task: String,
}

pub async fn admin_maintenance_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, WebError> {
    let ctx = load_viewer_context(&state, &auth).await?;
    let (sess, theme, _) = match require_admin(
        &state,
        &auth,
        Some(&params),
        &ctx.settings.theme_default_color_scheme,
    )? {
        AdminGate::Authorized(s, t, u) => (s, t, u),
        AdminGate::Redirect(r) => return Ok(r),
    };

    let (
        counts,
        recent_jobs,
        sampler_health,
        mirror_summary,
        recent_mirrors,
        storage_breakdown,
        db_health,
        scheduled_tasks,
    ) = tokio::try_join!(
        JobsRepo::queue_counts(&state.pool),
        JobsRepo::list_recent(&state.pool, 25),
        ActivityRepo::load_sampler_health(&state.pool),
        bw_db::v156::ExternalImageCacheRepo::cache_summary(&state.pool),
        bw_db::v156::ExternalImageCacheRepo::list_recent(&state.pool, 15),
        bw_db::v159_admin::AdminControlRepo::load_storage_breakdown(&state.pool),
        bw_db::v159_admin::AdminControlRepo::load_db_health(&state.pool),
        bw_db::v159_admin::AdminControlRepo::list_scheduled_tasks(&state.pool),
    )?;
    let presence_rows: i64 = sqlx::query_scalar("SELECT COUNT(*)::bigint FROM online_presence")
        .fetch_one(&state.pool)
        .await
        .unwrap_or(0);
    let embed_counts: Vec<(String, i64)> = sqlx::query_as(
        "SELECT provider, COUNT(*)::bigint FROM plg_embeds_cache WHERE status = 'ok' GROUP BY provider ORDER BY COUNT(*) DESC LIMIT 12",
    )
    .fetch_all(&state.pool)
    .await
    .unwrap_or_default();
    let embed_failed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint FROM plg_embeds_cache WHERE status IN ('failed', 'blocked')",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or(0);
    let federation_enabled = FederationRepo::is_enabled(&state.pool)
        .await
        .unwrap_or(false);
    let federation_followers = FederationRepo::count_followers(&state.pool, None)
        .await
        .unwrap_or(0);
    let ap_dead_jobs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint FROM jobs WHERE kind = 'ap.deliver' AND status = 'dead'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or(0);
    let subscribed_boards_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::bigint FROM ap_board_subscriptions")
            .fetch_one(&state.pool)
            .await
            .unwrap_or(0);

    let scheduled_vm: Vec<serde_json::Value> = scheduled_tasks
        .into_iter()
        .map(|t| {
            serde_json::json!({
                "task_key": t.task_key,
                "display_name": t.display_name,
                "description": t.description,
                "enabled": t.enabled,
                "interval_seconds": t.interval_seconds,
                "last_run_label": t.last_run_at.map(|ts| fmt_time(ts).1).unwrap_or_else(|| "Never".to_string()),
                "last_duration_ms": t.last_duration_ms,
                "last_status": t.last_status,
                "last_error": t.last_error,
                "next_run_label": fmt_time(t.next_run_at).1,
            })
        })
        .collect();
    let tables_vm: Vec<serde_json::Value> = db_health
        .tables
        .into_iter()
        .map(|t| {
            serde_json::json!({
                "table_name": t.table_name,
                "total_label": crate::forum_handlers::human_size(t.total_bytes),
                "index_label": crate::forum_handlers::human_size(t.index_bytes),
                "live_tuples": t.live_tuples,
                "dead_tuples": t.dead_tuples,
                "last_autovacuum": t.last_autovacuum.map(|ts| fmt_time(ts).1).unwrap_or_else(|| "—".to_string()),
                "last_autoanalyze": t.last_autoanalyze.map(|ts| fmt_time(ts).1).unwrap_or_else(|| "—".to_string()),
            })
        })
        .collect();
    let recent_mirrors_vm: Vec<serde_json::Value> = recent_mirrors
        .into_iter()
        .map(|m| {
            serde_json::json!({
                "url_hash": m.url_hash,
                "source_url": m.source_url,
                "status": m.status,
                "size_label": crate::forum_handlers::human_size(m.byte_size),
                "failure_reason": m.failure_reason,
                "fetched_label": fmt_time(m.fetched_at).1,
            })
        })
        .collect();
    let storage_backend = if state
        .config
        .storage
        .s3
        .as_ref()
        .is_some_and(|s| !s.bucket.trim().is_empty())
    {
        "S3 / R2"
    } else {
        "Local Disk"
    };

    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/admin_maintenance.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Maintenance".to_string() },
            "theme": theme,
            "page_title": "Maintenance & Control Tower",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "jobs": counts,
            "recent_jobs": recent_jobs,
            "theme_count": state.themes.load().list_themes().len(),
            "plugin_count": state.plugins.plugins().len(),
            "storage_backend": storage_backend,
            "smtp_enabled": state.config.smtp.enabled,
            "storage_breakdown": {
                "attachments_count": storage_breakdown.attachments_count,
                "attachments_label": crate::forum_handlers::human_size(storage_breakdown.attachments_bytes),
                "avatars_count": storage_breakdown.avatars_count,
                "mirrored_count": storage_breakdown.mirrored_images_count,
                "mirrored_label": crate::forum_handlers::human_size(storage_breakdown.mirrored_images_bytes),
                "embed_thumbs_count": storage_breakdown.embed_thumbnails_count,
                "embed_thumbs_label": crate::forum_handlers::human_size(storage_breakdown.embed_thumbnails_bytes),
                "exports_count": storage_breakdown.exports_count,
                "exports_label": crate::forum_handlers::human_size(storage_breakdown.exports_bytes),
                "smileys_count": storage_breakdown.smileys_count,
                "gifs_count": storage_breakdown.gifs_count,
            },
            "embed_cache_stats": {
                "mode": ctx.settings.embeds_mode,
                "budget_mb": ctx.settings.embeds_thumbnail_budget_mb,
                "thumb_bytes_label": crate::forum_handlers::human_size(storage_breakdown.embed_thumbnails_bytes),
                "failed_count": embed_failed,
                "providers": embed_counts.into_iter().map(|(p, c)| serde_json::json!({"provider": p, "count": c})).collect::<Vec<_>>(),
            },
            "sse_stats": {
                "enabled": ctx.settings.live_updates_enabled,
                "auto_load": ctx.settings.live_updates_auto_load,
                "active_subscribers": state.sse_active_subscribers.load(Ordering::Relaxed),
                "lagged_events": state.sse_lagged_events.load(Ordering::Relaxed),
                "presence_rows": presence_rows,
            },
            "federation_health": {
                "enabled": federation_enabled,
                "followers": federation_followers,
                "subscribed_boards": subscribed_boards_count,
                "ap_dead_jobs": ap_dead_jobs,
            },
            "search_health": {
                "backend": state.config.search.backend,
                "meili_configured": !state.config.search.meilisearch_url.trim().is_empty(),
            },
            "db_health": {
                "pg_version": db_health.pg_version,
                "total_size_label": crate::forum_handlers::human_size(db_health.total_bytes),
                "pool_size": db_health.pool_size,
                "pool_idle": db_health.pool_idle,
                "pool_max": state.config.database.max_connections,
                "tables": tables_vm,
            },
            "scheduled_tasks": scheduled_vm,
            "sampler_health": {
                "last_sampled_label": sampler_health.last_sampled_at.map(|ts| fmt_time(ts).1),
                "total_samples": sampler_health.total_samples,
                "months_indexed": sampler_health.months_indexed,
                "board_months_indexed": sampler_health.board_months_indexed,
            },
            "mirror_stats": {
                "mode": ctx.settings.mirror_external_images.as_str(),
                "ok_count": mirror_summary.0,
                "failed_count": mirror_summary.1,
                "total_bytes_label": crate::forum_handlers::human_size(mirror_summary.2),
                "budget_mb": ctx.settings.mirror_storage_budget_mb,
                "recent": recent_mirrors_vm,
            },
            "notice": params.get("notice").cloned(),
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn admin_maintenance_run_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<MaintenanceRunForm>,
) -> Result<Response, WebError> {
    let sess = require_admin_post(&auth)?;
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let notice = match form.task.as_str() {
        "recalculate_counters" => {
            let s = ForumRepo::recalculate_all_counters(&state.pool).await?;
            format!(
                "Counters recalculated (topics={}, boards={}, users={})",
                s.topics_updated, s.boards_updated, s.users_updated
            )
        }
        "prune_auth" => {
            let p = JobsRepo::prune_expired_auth_state(&state.pool).await?;
            let keys = JobsRepo::prune_abandoned_attachments(&state.pool, 24).await?;
            for (sk, tk) in &keys {
                let _ = state.blob_store.delete(sk).await;
                if let Some(t) = tk {
                    let _ = state.blob_store.delete(t).await;
                }
            }
            format!(
                "Pruned sessions={}, tokens={}, drafts={}",
                p.sessions_deleted,
                p.auth_tokens_deleted,
                keys.len()
            )
        }
        "activity_rollup" => {
            let rows = ActivityRepo::rollup_daily(&state.pool, 30).await?;
            let cur = ActivityRepo::refresh_current_month(&state.pool).await?;
            format!("Rolled up {rows} daily rows and refreshed {cur} current-month rows")
        }
        "activity_rebuild_history" => {
            let s = ActivityRepo::rebuild_all_history(&state.pool).await?;
            format!(
                "Rebuilt all-time activity history (months={}, board_months={}, heatmap_cells={}, daily={})",
                s.monthly_forum_rows, s.monthly_board_rows, s.heatmap_rows, s.daily_rows
            )
        }
        "activity_sample_now" => {
            let ctx = load_viewer_context(&state, &auth).await?;
            let sample =
                ActivityRepo::record_sample(&state.pool, ctx.settings.activity_track_guests)
                    .await?;
            format!(
                "Recorded online sample (members={}, hidden={}, spiders={}, guests={})",
                sample.members_online,
                sample.hidden_online,
                sample.spiders_online,
                sample.guests_online
            )
        }
        "rebuild_fts" => {
            let ctx = load_viewer_context(&state, &auth).await?;
            let res = sqlx::query(
                "UPDATE posts
                 SET search_tsv = setweight(to_tsvector($1::regconfig, COALESCE(subject, '')), 'A') ||
                                  setweight(to_tsvector($1::regconfig, COALESCE(body_raw, '')), 'B')",
            )
            .bind(&ctx.settings.search_ts_config)
            .execute(&state.pool)
            .await
            .map_err(|e| WebError::Database(e.into()))?;
            format!("Rebuilt FTS vectors for {} posts", res.rows_affected())
        }
        "backfill_embeds" => {
            let opts = crate::composer_handlers::load_embed_options(&state).await;
            let s = bw_plugins::embeds::backfill_post_embeds(&state.pool, &opts, 500).await?;
            format!(
                "Backfilled embeds across {} scanned posts ({} updated)",
                s.posts_scanned, s.posts_updated
            )
        }
        "mirror_external_images" => {
            let s = crate::v156_handlers::backfill_external_images(&state, 500)
                .await
                .map_err(WebError::Internal)?;
            format!(
                "External image mirror scan: {} posts scanned, {} unique URLs, {} mirrored, {} skipped/failed",
                s.posts_scanned, s.urls_seen, s.mirrored_ok, s.skipped_or_failed
            )
        }
        _ => return Err(WebError::BadRequest("Unknown maintenance task".to_string())),
    };

    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("notice", &notice)
        .finish();
    Ok(Redirect::to(&format!(
        "{}?{encoded}",
        state.urls.url_for("/admin/maintenance")
    ))
    .into_response())
}
