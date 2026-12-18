//! HTTP handlers for `PLG-005` Site-Wide Photo/Media Gallery & Member Albums (`gallery`).
//!
//! Hard privacy & security guarantees:
//! - Disabled by default; returns 404 on all `/plugins/gallery/*` routes when disabled.
//! - Thread photo aggregation strictly enforces `board.view` RBAC (`allowed_boards`).
//! - Album visibility (`public`, `members`, `private`) + Layer-1 Private Forum Mode enforced everywhere.
//! - Every uploaded album image undergoes strict magic-byte validation (`JPEG`/`PNG`/`WebP`/`GIF` only)
//!   and automatic lossless EXIF/GPS metadata stripping (`strip_image_metadata`) before storage.

use axum::body::Bytes;
use axum::extract::{Extension, Multipart, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use bw_core::media::{detect_mirrorable_image_mime, strip_image_metadata};
use bw_plugins::downloads::sanitize_download_filename;
use bw_plugins::gallery::{
    GalleryRepo, NewGalleryItemInput, can_view_album_visibility, normalize_visibility,
    parse_gallery_tags,
};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use crate::auth_middleware::{AuthContext, AuthenticatedSession, verify_csrf};
use crate::error::WebError;
use crate::forum_handlers::{
    SiteChrome, ViewerContext, fmt_time, human_size, load_viewer_context, resolve_page_theme,
    resource_path,
};
use crate::security_headers::CspNonce;
use crate::state::AppState;
use crate::themes::{ThemeResolutionInput, ThemeViewMeta};
use crate::url::slugify;

const MAX_GALLERY_IMAGE_BYTES: usize = 12 * 1024 * 1024;

#[derive(Debug, Deserialize)]
pub struct GalleryIndexQuery {
    pub tab: Option<String>,
    pub tag: Option<String>,
    pub q: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateAlbumForm {
    pub _csrf: Option<String>,
    pub title: String,
    pub description: Option<String>,
    pub visibility: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CsrfForm {
    pub _csrf: Option<String>,
}

fn can_upload_gallery(ctx: &ViewerContext, sess: &AuthenticatedSession) -> bool {
    if sess.identity.is_admin || sess.identity.is_staff {
        return true;
    }
    if ctx
        .evaluator()
        .can_global(Some(&sess.identity), "gallery.upload")
    {
        return true;
    }
    let has_explicit = sess.identity.effective_group_ids.iter().any(|gid| {
        ctx.snapshot
            .global_rules
            .contains_key(&(*gid, "gallery.upload".to_string()))
    });
    !has_explicit
}

fn admin_theme(state: &AppState, ctx: &ViewerContext, auth: &AuthContext) -> ThemeViewMeta {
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

pub async fn gallery_index_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<GalleryIndexQuery>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("gallery").await {
        return Err(WebError::NotFound(
            "Media Gallery plugin is disabled".to_string(),
        ));
    }
    let ctx = load_viewer_context(&state, &auth).await?;
    let viewer_id = auth.session.as_ref().map(|s| s.user.id);
    let viewer_is_staff = auth
        .session
        .as_ref()
        .is_some_and(|s| s.identity.is_staff || s.identity.is_admin);
    let viewer_is_admin = auth.session.as_ref().is_some_and(|s| s.identity.is_admin);

    let tab = match q.tab.as_deref() {
        Some("threads") => "threads",
        Some("albums") => "albums",
        _ => "all",
    };

    let active_tag = q
        .tag
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let (thread_media, albums, album_items) = tokio::try_join!(
        async {
            if tab == "albums" || active_tag.is_some() {
                Ok(Vec::new())
            } else {
                GalleryRepo::list_thread_photos_rbac(
                    &state.pool,
                    &ctx.allowed_boards,
                    q.q.as_deref(),
                    48,
                    0,
                )
                .await
            }
        },
        async {
            if tab == "threads" {
                Ok(Vec::new())
            } else {
                GalleryRepo::list_visible_albums(
                    &state.pool,
                    viewer_id,
                    viewer_is_staff,
                    q.q.as_deref(),
                    48,
                    0,
                )
                .await
            }
        },
        async {
            if tab == "threads" || tab == "albums" {
                Ok(Vec::new())
            } else {
                GalleryRepo::list_visible_items(
                    &state.pool,
                    viewer_id,
                    viewer_is_staff,
                    active_tag.as_deref(),
                    q.q.as_deref(),
                    48,
                    0,
                )
                .await
            }
        }
    )?;

    let thread_vm: Vec<serde_json::Value> = thread_media
        .into_iter()
        .map(|m| {
            let img_url = state.urls.url_for(&format!(
                "/attachments/{}/{}",
                m.attachment_id,
                slugify(&m.filename)
            ));
            serde_json::json!({
                "id": m.attachment_id,
                "image_url": img_url,
                "filename": m.filename,
                "caption": m.topic_title,
                "size_label": human_size(m.size_bytes),
                "source_label": format!("{} ({})", m.topic_title, m.board_name),
                "source_url": state.urls.url_for(&format!("/posts/{}", m.post_id)),
                "author_name": m.author_name,
                "created_label": fmt_time(m.created_at).1,
            })
        })
        .collect();

    let albums_vm: Vec<serde_json::Value> = albums
        .into_iter()
        .map(|a| {
            serde_json::json!({
                "id": a.id,
                "title": a.title,
                "description": a.description,
                "visibility": a.visibility,
                "item_count": a.item_count,
                "owner_name": a.owner_name,
                "owner_url": state.urls.url_for(&resource_path("users", a.owner_id, &a.owner_username)),
                "url": state.urls.url_for(&format!("/plugins/gallery/albums/{}", a.id)),
                "cover_url": a.cover_item_id.map(|cid| state.urls.url_for(&format!("/plugins/gallery/items/{cid}/image"))),
                "updated_label": fmt_time(a.updated_at).1,
            })
        })
        .collect();

    let items_vm: Vec<serde_json::Value> = album_items
        .into_iter()
        .map(|i| {
            serde_json::json!({
                "id": i.id,
                "album_id": i.album_id,
                "album_title": i.album_title,
                "album_url": state.urls.url_for(&format!("/plugins/gallery/albums/{}", i.album_id)),
                "image_url": state.urls.url_for(&format!("/plugins/gallery/items/{}/image", i.id)),
                "filename": i.filename,
                "caption": i.caption,
                "tags": i.tags,
                "size_label": human_size(i.size_bytes),
                "uploader_name": i.uploader_name,
                "created_label": fmt_time(i.created_at).1,
            })
        })
        .collect();

    let can_create_album = auth
        .session
        .as_ref()
        .is_some_and(|s| can_upload_gallery(&ctx, s));

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/gallery_index.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Media Gallery".to_string() },
            "theme": theme,
            "page_title": "Media Gallery",
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": viewer_is_admin,
            "viewer_is_staff": viewer_is_staff,
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "tab": tab,
            "active_tag": active_tag.unwrap_or_default(),
            "search_q": q.q.unwrap_or_default(),
            "can_create_album": can_create_album,
            "thread_photos": thread_vm,
            "albums": albums_vm,
            "album_items": items_vm,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn gallery_create_album_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<CreateAlbumForm>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("gallery").await {
        return Err(WebError::NotFound(
            "Media Gallery plugin is disabled".to_string(),
        ));
    }
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let ctx = load_viewer_context(&state, &auth).await?;
    if !can_upload_gallery(&ctx, sess) {
        return Err(WebError::Forbidden(
            "You do not have permission to create albums.".to_string(),
        ));
    }

    let title = form.title.trim();
    if title.is_empty() || title.len() > 120 {
        return Err(WebError::BadRequest(
            "Album title must be 1..120 characters.".to_string(),
        ));
    }
    let vis = normalize_visibility(form.visibility.as_deref().unwrap_or("public"));
    let album_id = GalleryRepo::create_album(
        &state.pool,
        sess.user.user_id(),
        title,
        &slugify(title),
        form.description.as_deref().unwrap_or(""),
        vis,
    )
    .await?;

    Ok(Redirect::to(
        &state
            .urls
            .url_for(&format!("/plugins/gallery/albums/{album_id}")),
    )
    .into_response())
}

pub async fn gallery_album_detail_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Path(album_id): Path<i64>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("gallery").await {
        return Err(WebError::NotFound(
            "Media Gallery plugin is disabled".to_string(),
        ));
    }
    let ctx = load_viewer_context(&state, &auth).await?;
    let viewer_id = auth.session.as_ref().map(|s| s.user.id);
    let viewer_is_staff = auth
        .session
        .as_ref()
        .is_some_and(|s| s.identity.is_staff || s.identity.is_admin);
    let viewer_is_admin = auth.session.as_ref().is_some_and(|s| s.identity.is_admin);

    let Some(album) = GalleryRepo::get_album(&state.pool, album_id).await? else {
        return Err(WebError::NotFound("Album not found".to_string()));
    };
    if !can_view_album_visibility(
        &album.visibility,
        album.owner_id,
        viewer_id,
        viewer_is_staff,
    ) {
        return Err(WebError::NotFound("Album not found".to_string()));
    }

    let items = GalleryRepo::list_album_items(&state.pool, album_id).await?;
    let items_vm: Vec<serde_json::Value> = items
        .into_iter()
        .map(|i| {
            serde_json::json!({
                "id": i.id,
                "image_url": state.urls.url_for(&format!("/plugins/gallery/items/{}/image", i.id)),
                "filename": i.filename,
                "caption": i.caption,
                "tags": i.tags,
                "size_label": human_size(i.size_bytes),
                "exif_stripped": i.exif_stripped,
                "created_label": fmt_time(i.created_at).1,
            })
        })
        .collect();

    let can_manage = viewer_id == Some(album.owner_id) || viewer_is_staff;
    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/gallery_album.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Media Album".to_string() },
            "theme": theme,
            "page_title": album.title,
            "csp_nonce": nonce.0,
            "csrf_token": auth.session.as_ref().map_or("", |s| s.csrf_token.as_str()),
            "viewer_authenticated": auth.session.is_some(),
            "viewer_is_admin": viewer_is_admin,
            "viewer_is_staff": viewer_is_staff,
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "album": {
                "id": album.id,
                "title": album.title,
                "description": album.description,
                "visibility": album.visibility,
                "item_count": album.item_count,
                "owner_name": album.owner_name,
                "owner_url": state.urls.url_for(&resource_path("users", album.owner_id, &album.owner_username)),
            },
            "items": items_vm,
            "can_manage": can_manage,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn gallery_album_upload_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(album_id): Path<i64>,
    mut multipart: Multipart,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("gallery").await {
        return Err(WebError::NotFound(
            "Media Gallery plugin is disabled".to_string(),
        ));
    }
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    let Some(album) = GalleryRepo::get_album(&state.pool, album_id).await? else {
        return Err(WebError::NotFound("Album not found".to_string()));
    };
    if sess.user.id != album.owner_id && !sess.identity.is_admin && !sess.identity.is_staff {
        return Err(WebError::Forbidden(
            "Only the album owner or staff can upload images to this album.".to_string(),
        ));
    }

    let mut csrf: Option<String> = None;
    let mut caption = String::new();
    let mut tags_raw = String::new();
    let mut filename = "photo.jpg".to_string();
    let mut image_bytes: Option<Vec<u8>> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| WebError::BadRequest(format!("Invalid multipart form: {e}")))?
    {
        let name = field.name().unwrap_or("").to_string();
        if name == "image" {
            if let Some(fnm) = field.file_name() {
                filename = sanitize_download_filename(fnm);
            }
            let data = field
                .bytes()
                .await
                .map_err(|e| WebError::BadRequest(format!("Failed reading image upload: {e}")))?;
            if !data.is_empty() {
                if data.len() > MAX_GALLERY_IMAGE_BYTES {
                    return Err(WebError::BadRequest(
                        "Image exceeds 12 MB limit.".to_string(),
                    ));
                }
                image_bytes = Some(data.to_vec());
            }
        } else {
            let val = field.text().await.unwrap_or_default();
            match name.as_str() {
                "_csrf" => csrf = Some(val),
                "caption" => caption = val,
                "tags" => tags_raw = val,
                _ => {}
            }
        }
    }

    verify_csrf(&state, &headers, sess, csrf.as_deref())?;
    let Some(raw_img) = image_bytes else {
        return Err(WebError::BadRequest(
            "An image file is required.".to_string(),
        ));
    };
    // Strict magic-byte raster check (rejects SVG, HTML, executables)
    let Some((mime, ext)) = detect_mirrorable_image_mime(&raw_img) else {
        return Err(WebError::BadRequest(
            "Only valid JPEG, PNG, WebP, or GIF images are permitted.".to_string(),
        ));
    };

    // Mandatory lossless EXIF/GPS metadata stripping before hashing or writing to storage!
    let stripped = strip_image_metadata(mime, &raw_img);
    let digest = Sha256::digest(&stripped).to_vec();
    let hex_hash = hex::encode(&digest);
    let storage_key = format!(
        "plg_gallery/{}/{album_id}_{}.{ext}",
        &hex_hash[0..2],
        &hex_hash[0..16]
    );
    let size_bytes = i64::try_from(stripped.len()).unwrap_or(0);
    state
        .blob_store
        .put(&storage_key, Bytes::from(stripped))
        .await
        .map_err(|e| WebError::Internal(format!("Storage write failed: {e}")))?;

    let tags = parse_gallery_tags(&tags_raw);
    GalleryRepo::add_item(
        &state.pool,
        NewGalleryItemInput {
            album_id,
            uploader_id: sess.user.user_id(),
            filename: &filename,
            mime_type: mime,
            size_bytes,
            sha256: &digest,
            storage_key: &storage_key,
            caption: &caption,
            tags: &tags,
        },
    )
    .await?;

    Ok(Redirect::to(
        &state
            .urls
            .url_for(&format!("/plugins/gallery/albums/{album_id}")),
    )
    .into_response())
}

pub async fn gallery_item_image_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(item_id): Path<i64>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("gallery").await {
        return Err(WebError::NotFound(
            "Media Gallery plugin is disabled".to_string(),
        ));
    }
    let viewer_id = auth.session.as_ref().map(|s| s.user.id);
    let viewer_is_staff = auth
        .session
        .as_ref()
        .is_some_and(|s| s.identity.is_staff || s.identity.is_admin);

    let Some(item) = GalleryRepo::get_item(&state.pool, item_id).await? else {
        return Err(WebError::NotFound("Image not found".to_string()));
    };
    if !can_view_album_visibility(
        &item.album_visibility,
        item.album_owner_id,
        viewer_id,
        viewer_is_staff,
    ) {
        return Err(WebError::NotFound("Image not found".to_string()));
    }

    let Some(data) = state
        .blob_store
        .get(&item.storage_key)
        .await
        .map_err(|_| WebError::NotFound("Image missing from storage".to_string()))?
    else {
        return Err(WebError::NotFound("Image missing from storage".to_string()));
    };

    let mut headers = HeaderMap::new();
    if let Ok(ct) = HeaderValue::from_str(&item.mime_type) {
        headers.insert(header::CONTENT_TYPE, ct);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=300"),
    );
    Ok((StatusCode::OK, headers, data).into_response())
}

pub async fn gallery_item_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(item_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfForm>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("gallery").await {
        return Err(WebError::NotFound(
            "Media Gallery plugin is disabled".to_string(),
        ));
    }
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let Some(item) = GalleryRepo::get_item(&state.pool, item_id).await? else {
        return Err(WebError::NotFound("Image not found".to_string()));
    };
    if sess.user.id != item.album_owner_id && !sess.identity.is_admin && !sess.identity.is_staff {
        return Err(WebError::Forbidden(
            "Only the album owner or staff can delete this image.".to_string(),
        ));
    }
    if let Some((album_id, key)) = GalleryRepo::delete_item(&state.pool, item_id).await? {
        let _ = state.blob_store.delete(&key).await;
        return Ok(Redirect::to(
            &state
                .urls
                .url_for(&format!("/plugins/gallery/albums/{album_id}")),
        )
        .into_response());
    }
    Ok(Redirect::to(&state.urls.url_for("/plugins/gallery")).into_response())
}

pub async fn gallery_album_delete_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(album_id): Path<i64>,
    axum::Form(form): axum::Form<CsrfForm>,
) -> Result<Response, WebError> {
    if !state.is_plugin_enabled("gallery").await {
        return Err(WebError::NotFound(
            "Media Gallery plugin is disabled".to_string(),
        ));
    }
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;
    let Some(album) = GalleryRepo::get_album(&state.pool, album_id).await? else {
        return Err(WebError::NotFound("Album not found".to_string()));
    };
    if sess.user.id != album.owner_id && !sess.identity.is_admin && !sess.identity.is_staff {
        return Err(WebError::Forbidden(
            "Only the album owner or staff can delete this album.".to_string(),
        ));
    }
    let keys = GalleryRepo::delete_album(&state.pool, album_id).await?;
    for k in keys {
        let _ = state.blob_store.delete(&k).await;
    }
    Ok(Redirect::to(&state.urls.url_for("/plugins/gallery?tab=albums")).into_response())
}

pub async fn admin_gallery_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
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
    let plugin_enabled = state.is_plugin_enabled("gallery").await;
    let (album_count, item_count) = GalleryRepo::stats_summary(&state.pool).await?;

    let theme = admin_theme(&state, &ctx, &auth);
    let html = state.themes.load().render(
        "default",
        "pages/admin_plugin_gallery.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Media Gallery".to_string() },
            "theme": theme,
            "page_title": "Plugin — Site-Wide Media Gallery",
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": true,
            "viewer_is_staff": true,
            "unread_badge": ctx.unread_badge,
            "plugin_enabled": plugin_enabled,
            "album_count": album_count,
            "item_count": item_count,
        }),
    )?;
    Ok(Html(html).into_response())
}
