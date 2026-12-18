//! Composable Feature Packs & Searchable Individual Features Admin Manager (`/admin/features`, `BP-039`).
//!
//! Backed non-destructively by the existing `settings` JSONB store and first-party plugin switches.

use std::collections::HashSet;
use std::sync::atomic::Ordering;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use bw_core::features::{
    CORE_FORUM_CAPABILITIES, FEATURE_CATALOG, FEATURE_PACKS, FeatureCategory, PackState,
    evaluate_feature_impacts, find_feature, pack_state,
};
use bw_db::moderation::AuditRepo;
use bw_db::settings::{MirrorExternalImagesMode, SettingsRepo};
use bw_db::wave2::ProbationPolicy;
use serde::Deserialize;
use sqlx::types::ipnetwork::IpNetwork;

use crate::auth_middleware::{AuthContext, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::error::WebError;
use crate::forum_handlers::{SiteChrome, load_viewer_context};
use crate::security_headers::CspNonce;
use crate::state::AppState;
use crate::themes::{ThemeResolutionInput, ThemeViewMeta};

#[derive(Debug, Deserialize)]
pub struct AdminFeaturesQuery {
    pub saved: Option<String>,
}

fn admin_features_theme(
    state: &AppState,
    ctx: &crate::forum_handlers::ViewerContext,
    auth: &AuthContext,
) -> ThemeViewMeta {
    let mut theme = state.themes.load().resolve_theme(&ThemeResolutionInput {
        is_admin_route: true,
        viewer_is_admin: true,
        site_default_theme: "default",
        site_default_scheme: &ctx.settings.theme_default_color_scheme,
        user_color_scheme: auth
            .session
            .as_ref()
            .and_then(|s| s.user.color_scheme.as_deref()),
        ..Default::default()
    });
    state.attach_dev_switcher(&mut theme, Some(auth));
    theme.live = crate::forum_handlers::build_live_chrome_meta(ctx, auth);
    theme
}

async fn load_enabled_feature_set(
    state: &AppState,
    settings: &bw_db::settings::SiteSettings,
) -> HashSet<String> {
    let mut set = HashSet::new();
    let mut put = |id: &str, on: bool| {
        if on {
            set.insert(id.to_string());
        }
    };

    put("live_updates.enabled", settings.live_updates_enabled);
    put("live_updates.auto_load", settings.live_updates_auto_load);
    put(
        "live_updates.presence_refresh",
        settings.live_updates_presence_refresh,
    );
    put("live_updates.popovers", settings.live_updates_popovers);
    put("live_updates.mod_badge", settings.live_updates_mod_badge);
    put(
        "live_updates.desktop_notifications",
        settings.live_updates_desktop_notifications,
    );
    put("feature.visual_composer", settings.feature_visual_composer);
    put("feature.topic_ratings", settings.feature_topic_ratings);
    put("feature.tags", settings.feature_tags);
    put("feature.mentions", settings.feature_mentions);
    put("feature.solutions", settings.feature_solutions);
    put("feature.threadmarks", settings.feature_threadmarks);
    put("feature.backlinks", settings.feature_backlinks);
    put("feature.saved_searches", settings.feature_saved_searches);
    put("feature.custom_pages", settings.feature_custom_pages);
    put("feature.oidc_login", settings.feature_oidc_login);
    put(
        "feature.subscribed_boards",
        settings.feature_subscribed_boards,
    );
    put("uploads.video_enabled", settings.upload_video_enabled);
    put("uploads.audio_enabled", settings.upload_audio_enabled);
    put("feature.ip_allowlist", settings.feature_ip_allowlist);
    put("feature.webhooks", settings.feature_webhooks);
    put("feature.wasm_plugins", settings.feature_wasm_plugins);

    put("site.private_forum_mode", !settings.allow_guest_access);
    put(
        "site.hide_stats_from_guests",
        settings.hide_stats_from_guests,
    );
    put(
        "media.mirror_external_images",
        settings.mirror_external_images != MirrorExternalImagesMode::Off,
    );

    put(
        "plugin.embeds.enabled",
        state.is_plugin_enabled("embeds").await,
    );
    put(
        "plugin.reactions.enabled",
        state.is_plugin_enabled("reactions").await,
    );
    put(
        "plugin.bookmarks.enabled",
        state.is_plugin_enabled("bookmarks").await,
    );
    put(
        "plugin.activity.enabled",
        state.is_plugin_enabled("activity").await,
    );
    put(
        "plugin.rss_importer.enabled",
        state.is_plugin_enabled("rss_importer").await,
    );
    put(
        "plugin.bluesky_crosspost.enabled",
        state.is_plugin_enabled("bluesky_crosspost").await,
    );
    put(
        "plugin.sponsors.enabled",
        state.is_plugin_enabled("sponsors").await,
    );
    put(
        "plugin.classifieds.enabled",
        state.is_plugin_enabled("classifieds").await,
    );
    put(
        "plugin.downloads.enabled",
        state.is_plugin_enabled("downloads").await,
    );
    put(
        "plugin.gallery.enabled",
        state.is_plugin_enabled("gallery").await,
    );

    let fed_enabled = SettingsRepo::get_raw(&state.pool, "federation.enabled")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    put("federation.enabled", fed_enabled);

    let probation_thresh = ProbationPolicy::load(&state.pool)
        .await
        .map(|p| p.post_threshold)
        .unwrap_or(0);
    put("security.probation_enabled", probation_thresh > 0);

    set
}

/// Renders `/admin/features` with composable Feature Packs, searchable Individual Features,
/// and the right-hand Active Configuration Summary + conflict/impact callouts.
pub async fn admin_features_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<AdminFeaturesQuery>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok(Redirect::to(&state.urls.url_for("/login")).into_response());
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Administrator access required.".to_string(),
        ));
    }

    let ctx = load_viewer_context(&state, &auth).await?;
    let enabled_set = load_enabled_feature_set(&state, &ctx.settings).await;
    let callouts = evaluate_feature_impacts(&enabled_set);

    let mut active_pack_features: HashSet<&str> = HashSet::new();
    let packs_vm: Vec<serde_json::Value> = FEATURE_PACKS
        .iter()
        .map(|pack| {
            let st = pack_state(pack, &enabled_set);
            let is_full = st == PackState::Full;
            if is_full {
                for fid in pack.included_features {
                    active_pack_features.insert(fid);
                }
            }
            let included_vm: Vec<serde_json::Value> = pack
                .included_features
                .iter()
                .filter_map(|fid| find_feature(fid))
                .map(|f| {
                    serde_json::json!({
                        "id": f.id,
                        "label": f.label,
                        "enabled": enabled_set.contains(f.id),
                        "outbound_network": f.outbound_network,
                    })
                })
                .collect();
            let optional_vm: Vec<serde_json::Value> = pack
                .optional_features
                .iter()
                .filter_map(|fid| find_feature(fid))
                .map(|f| {
                    serde_json::json!({
                        "id": f.id,
                        "label": f.label,
                        "description": f.description,
                        "enabled": enabled_set.contains(f.id),
                        "outbound_network": f.outbound_network,
                    })
                })
                .collect();
            serde_json::json!({
                "id": pack.id,
                "name": pack.name,
                "tagline": pack.tagline,
                "description": pack.description,
                "state": match st {
                    PackState::Full => "full",
                    PackState::Partial => "partial",
                    PackState::Off => "off",
                },
                "checked": is_full,
                "included_ids": pack.included_features,
                "optional_ids": pack.optional_features,
                "included": included_vm,
                "optional": optional_vm,
            })
        })
        .collect();

    let groups_vm: Vec<serde_json::Value> = FeatureCategory::all()
        .iter()
        .map(|cat| {
            let items: Vec<serde_json::Value> = FEATURE_CATALOG
                .iter()
                .filter(|f| f.category == *cat)
                .map(|f| {
                    let is_enabled = enabled_set.contains(f.id);
                    let via_pack = active_pack_features.contains(f.id);
                    let pack_names: Vec<&str> = FEATURE_PACKS
                        .iter()
                        .filter(|p| {
                            p.included_features.contains(&f.id)
                                || p.optional_features.contains(&f.id)
                        })
                        .map(|p| p.name)
                        .collect();
                    serde_json::json!({
                        "id": f.id,
                        "label": f.label,
                        "description": f.description,
                        "enabled": is_enabled,
                        "outbound_network": f.outbound_network,
                        "via_pack": via_pack,
                        "pack_names": pack_names,
                    })
                })
                .collect();
            serde_json::json!({
                "label": cat.label(),
                "items": items,
            })
        })
        .collect();

    let individual_overrides: Vec<serde_json::Value> = FEATURE_CATALOG
        .iter()
        .filter(|f| enabled_set.contains(f.id) && !active_pack_features.contains(f.id))
        .map(|f| serde_json::json!({ "id": f.id, "label": f.label }))
        .collect();

    let core_vm: Vec<serde_json::Value> = CORE_FORUM_CAPABILITIES
        .iter()
        .map(|(title, desc)| serde_json::json!({ "title": title, "description": desc }))
        .collect();

    let theme = admin_features_theme(&state, &ctx, &auth);
    let html = state.themes.load().render(
        "default",
        "pages/admin_features.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Feature Packs & Catalog".to_string() },
            "theme": theme,
            "page_title": "Admin — Feature Packs",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "saved": q.saved.as_deref() == Some("1"),
            "core_capabilities": core_vm,
            "packs": packs_vm,
            "feature_groups": groups_vm,
            "individual_overrides": individual_overrides,
            "callouts": callouts,
        }),
    )?;
    Ok(Html(html).into_response())
}

/// Persists `/admin/features` non-destructively to `settings` + first-party plugin switches.
pub async fn admin_features_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    if !sess.identity.is_admin {
        return Err(WebError::Forbidden(
            "Administrator access required.".to_string(),
        ));
    }

    let mut csrf: Option<String> = None;
    let mut selected: HashSet<String> = HashSet::new();
    for (k, v) in url::form_urlencoded::parse(&body) {
        if k == "_csrf" {
            csrf = Some(v.into_owned());
        } else if k == "feature" {
            selected.insert(v.into_owned());
        } else if let Some(fid) = k.strip_prefix("feat__")
            && matches!(v.as_ref(), "1" | "true" | "on")
        {
            selected.insert(fid.to_string());
        }
    }
    verify_csrf(&state, &headers, sess, csrf.as_deref())?;

    let uid = Some(sess.user.user_id());
    let current_settings = SettingsRepo::load_all(&state.pool).await?;

    // Standard boolean settings keys backed directly by `settings` JSONB.
    let direct_bool_keys = [
        "live_updates.enabled",
        "live_updates.auto_load",
        "live_updates.presence_refresh",
        "live_updates.popovers",
        "live_updates.mod_badge",
        "live_updates.desktop_notifications",
        "feature.visual_composer",
        "feature.topic_ratings",
        "feature.tags",
        "feature.mentions",
        "feature.solutions",
        "feature.threadmarks",
        "feature.backlinks",
        "feature.saved_searches",
        "feature.custom_pages",
        "feature.oidc_login",
        "feature.subscribed_boards",
        "uploads.video_enabled",
        "uploads.audio_enabled",
        "feature.ip_allowlist",
        "feature.webhooks",
        "feature.wasm_plugins",
        "site.hide_stats_from_guests",
        "plugin.embeds.enabled",
        "plugin.reactions.enabled",
        "plugin.bookmarks.enabled",
        "plugin.activity.enabled",
        "plugin.rss_importer.enabled",
        "plugin.bluesky_crosspost.enabled",
        "plugin.sponsors.enabled",
        "plugin.classifieds.enabled",
        "plugin.downloads.enabled",
        "plugin.gallery.enabled",
        "federation.enabled",
    ];

    for key in direct_bool_keys {
        let on = selected.contains(key);
        SettingsRepo::set_raw(&state.pool, key, serde_json::json!(on), uid).await?;
    }

    // Private Forum Mode maps cleanly to inverted `site.allow_guest_access`.
    let allow_guests = !selected.contains("site.private_forum_mode");
    SettingsRepo::set_raw(
        &state.pool,
        "site.allow_guest_access",
        serde_json::json!(allow_guests),
        uid,
    )
    .await?;
    state
        .allow_guest_access
        .store(allow_guests, Ordering::Relaxed);

    // External Image Mirroring: toggling on preserves `mirror_all` if already set, else `mirror_new`.
    let mirror_on = selected.contains("media.mirror_external_images");
    let next_mirror = if mirror_on {
        if current_settings.mirror_external_images == MirrorExternalImagesMode::MirrorAll {
            "mirror_all"
        } else {
            "mirror_new"
        }
    } else {
        "off"
    };
    SettingsRepo::set_raw(
        &state.pool,
        "media.mirror_external_images",
        serde_json::json!(next_mirror),
        uid,
    )
    .await?;

    // New-Member Probation: toggling on sets threshold=3 if currently 0 (preserving custom threshold).
    let probation_on = selected.contains("security.probation_enabled");
    let cur_prob = ProbationPolicy::load(&state.pool)
        .await
        .map(|p| p.post_threshold)
        .unwrap_or(0);
    let next_prob = if probation_on {
        if cur_prob > 0 { cur_prob } else { 3 }
    } else {
        0
    };
    SettingsRepo::set_raw(
        &state.pool,
        "security.probation_post_threshold",
        serde_json::json!(next_prob),
        uid,
    )
    .await?;

    state.invalidate_metadata_cache();

    let callouts = evaluate_feature_impacts(&selected);
    AuditRepo::record(
        &state.pool,
        uid,
        &sess.user.display_name,
        "admin.features.update",
        "settings",
        None,
        Some(IpNetwork::from(client_ip)),
        serde_json::json!({
            "enabled_count": selected.len(),
            "private_forum_mode": !allow_guests,
            "live_updates_enabled": selected.contains("live_updates.enabled"),
        }),
    )
    .await?;

    let wants_json = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("application/json"));
    if wants_json {
        return Ok(Json(serde_json::json!({
            "ok": true,
            "enabled_count": selected.len(),
            "callouts": callouts,
        }))
        .into_response());
    }

    Ok(Redirect::to(&state.urls.url_for("/admin/features?saved=1")).into_response())
}
