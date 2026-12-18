//! Composer handlers (New Topic, Reply, Edit keeping format, Revisions, Preview, Drafts,
//! Multipart Attachments, and Sandboxed Serving + X-Accel-Redirect).

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use axum::Json;
use axum::extract::{Extension, Multipart, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use bw_bbcode::{AttachmentRef, RenderContext, SmileyDef, render_bbcode, render_markdown};
use bw_core::blob::attachment_storage_key;
use bw_core::diff::{DiffLine, compute_line_diff};
use bw_core::media::strip_image_metadata;
use bw_core::plugin::{ModerationDecision, PostGuardInput};
use bw_core::types::{AttachmentId, BoardId, BodyFormat, PostId, TopicId, UserId};
use bw_core::ux::format_single_quote;
use bw_db::admin::AdminRepo;
use bw_db::beyond::{BacklinkRepo, SlowModeRepo};
use bw_db::forum::{CreateReplyInput, CreateTopicInput, ForumRepo};
use bw_db::jobs::JobsRepo;
use bw_db::media::{AttachmentRecord, MediaRepo, NewAttachmentInput};
use bw_db::polls::{NewPollInput, PollRepo};
use bw_db::rbac::RbacRepo;
use bw_db::social::{NotificationRepo, PrefixRepo, WatchRepo};
use bw_db::tags::TagRepo;
use bw_db::users::UserRepo;
use bw_db::v14::BoardTemplateRepo;
use bw_db::wave2::ProbationPolicy;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use sqlx::types::ipnetwork::IpNetwork;

use crate::auth_middleware::{AuthContext, verify_csrf};
use crate::client_ip::ResolvedClientIp;
use crate::ecosystem_handlers::maybe_enqueue_ap_post_fanout;
use crate::error::WebError;
use crate::forum_handlers::{
    SiteChrome, fmt_time, human_size, load_toolbar_smileys_json, load_viewer_context,
    resolve_page_theme, resource_path,
};
use crate::security_headers::CspNonce;
use crate::state::{AppState, LiveEvent};
use crate::url::slugify;
use crate::webhooks::enqueue_domain_event;

#[derive(Debug, Deserialize)]
pub struct NewTopicForm {
    _csrf: Option<String>,
    title: String,
    prefix_id: Option<String>,
    tags: Option<String>,
    body_raw: String,
    body_format: Option<String>,
    attachment_ids: Option<String>,
    poll_question: Option<String>,
    poll_choices: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    poll_max_votes: Option<i16>,
    poll_change_vote: Option<String>,
    poll_hide_results_mode: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    poll_expires_days: Option<i64>,
    classified_status: Option<String>,
    classified_price: Option<String>,
    classified_currency: Option<String>,
    classified_location: Option<String>,
    classified_condition: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    classified_expiry_days: Option<i32>,
}

#[derive(Debug, Deserialize)]
pub struct ReplyForm {
    _csrf: Option<String>,
    subject: Option<String>,
    body_raw: String,
    body_format: Option<String>,
    attachment_ids: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct EditPostForm {
    _csrf: Option<String>,
    subject: Option<String>,
    body_raw: String,
    edit_reason: Option<String>,
    attachment_ids: Option<String>,
    remove_attachment_ids: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PreviewForm {
    _csrf: Option<String>,
    body_raw: String,
    body_format: Option<String>,
    attachment_ids: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    post_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct QuoteQuery {
    format: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DraftForm {
    _csrf: Option<String>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    board_id: Option<i64>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    topic_id: Option<i64>,
    subject: Option<String>,
    body_raw: Option<String>,
    body_format: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DraftQuery {
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    board_id: Option<i64>,
    #[serde(default, deserialize_with = "crate::serde_form::empty_string_as_none")]
    topic_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct AttachmentDownloadQuery {
    pub thumb: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct UploadedAttachmentJson {
    pub id: i64,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub size_label: String,
    pub url: String,
    pub is_image: bool,
    pub is_video: bool,
    pub is_audio: bool,
    pub poster_url: Option<String>,
}

pub async fn new_topic_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Path(board_id): Path<i64>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok((
            StatusCode::FOUND,
            [(header::LOCATION, state.urls.url_for("/login"))],
        )
            .into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let bid = BoardId(board_id);
    if !eval.can_board(Some(&sess.identity), "topic.create", bid) {
        return Err(WebError::Forbidden("Cannot create topics here".to_string()));
    }
    if bw_db::federation::FederationRepo::board_has_read_only_federated_subscription(
        &state.pool,
        bid,
    )
    .await
    .unwrap_or(false)
    {
        return Err(WebError::Forbidden(
            "This board is a read-only subscribed federated mirror.".to_string(),
        ));
    }
    let Some(board) = ForumRepo::get_board(&state.pool, bid).await? else {
        return Err(WebError::NotFound("Board not found".to_string()));
    };
    let draft = MediaRepo::get_draft(&state.pool, sess.user.user_id(), Some(bid), None).await?;
    let board_template = if draft.is_none() {
        BoardTemplateRepo::get_template(&state.pool, bid).await?
    } else {
        String::new()
    };
    let initial_body = draft
        .as_ref()
        .map_or(board_template.as_str(), |d| d.body_raw.as_str());
    let prefixes = PrefixRepo::list_board_prefixes(&state.pool, bid).await?;
    let prefixes_vm: Vec<serde_json::Value> = prefixes
        .into_iter()
        .map(|p| serde_json::json!({ "id": p.id, "name": p.name }))
        .collect();
    let can_create_poll = eval.can_board(Some(&sess.identity), "topic.create_poll", bid);
    let can_upload_attachment = eval.can_board(Some(&sess.identity), "attachment.upload", bid);
    let toolbar_smileys = AdminRepo::list_smileys(&state.pool)
        .await
        .map(|list| load_toolbar_smileys_json(&state.urls, &list))
        .unwrap_or_default();

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, Some(&board));
    let tid = theme.id.clone();
    let gif_picker_enabled = crate::v15_handlers::gif_picker_enabled(&state).await;
    let classified_board_vm = if state.is_plugin_enabled("classifieds").await {
        bw_plugins::classifieds::ClassifiedsRepo::get_board_config(&state.pool, bid)
            .await
            .ok()
            .flatten()
            .filter(|c| c.enabled)
            .map(|c| {
                serde_json::json!({
                    "default_currency": c.default_currency,
                    "default_expiry_days": c.default_expiry_days,
                    "conditions": bw_plugins::classifieds::CLASSIFIED_CONDITIONS,
                })
            })
    } else {
        None
    };
    let html = state.themes.load().render(
        &tid,
        "pages/composer.html",
        serde_json::json!({
            "classified_board": classified_board_vm,
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "New Topic".to_string() },
            "theme": theme,
            "page_title": format!("New Topic — {}", board.name),
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "viewer_composer_mode": sess.user.composer_mode,
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "gif_picker_enabled": gif_picker_enabled,
            "can_upload_attachment": can_upload_attachment,
            "toolbar_smileys": toolbar_smileys,
            "existing_attachments": serde_json::json!([]),
            "edit_post_id": serde_json::Value::Null,
            "back_url": state.urls.url_for(&resource_path("boards", board.id, &board.slug)),
            "back_label": board.name,
            "form_action": state.urls.url_for(&format!("/boards/{board_id}/new-topic")),
            "show_title": true,
            "show_subject": false,
            "is_edit": false,
            "prefixes": prefixes_vm,
            "require_prefix": board.require_prefix,
            "can_create_poll": can_create_poll,
            "allow_format_choice": ctx.settings.allow_format_choice,
            "format_val": draft.as_ref().map_or("markdown", |d| d.body_format.as_str()),
            "title_val": draft.as_ref().map_or("", |d| d.subject.as_str()),
            "body_val": initial_body,
            "submit_label": "Publish Topic",
            "error": serde_json::Value::Null,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn new_topic_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(board_id): Path<i64>,
    axum::Form(form): axum::Form<NewTopicForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let bid = BoardId(board_id);
    if !eval.can_board(Some(&sess.identity), "topic.create", bid) {
        return Err(WebError::Forbidden("Cannot create topics here".to_string()));
    }
    if bw_db::federation::FederationRepo::board_has_read_only_federated_subscription(
        &state.pool,
        bid,
    )
    .await
    .unwrap_or(false)
    {
        return Err(WebError::Forbidden(
            "This board is a read-only subscribed federated mirror.".to_string(),
        ));
    }

    let title = form.title.trim().to_string();
    let body_raw = form.body_raw.trim().to_string();
    if title.is_empty() || body_raw.is_empty() {
        return Err(WebError::BadRequest(
            "Topic title and message body cannot be empty.".to_string(),
        ));
    }

    let Some(board) = ForumRepo::get_board(&state.pool, bid).await? else {
        return Err(WebError::NotFound("Board not found".to_string()));
    };
    let chosen_prefix_id = form
        .prefix_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse::<i64>()
                .map_err(|_| WebError::BadRequest("Invalid topic prefix.".to_string()))
        })
        .transpose()?;
    if board.require_prefix && chosen_prefix_id.is_none() {
        return Err(WebError::BadRequest(
            "A topic prefix is required in this board.".to_string(),
        ));
    }
    if let Some(pid) = chosen_prefix_id
        && !PrefixRepo::is_prefix_allowed_on_board(&state.pool, bid, pid).await?
    {
        return Err(WebError::BadRequest(
            "Selected prefix is not allowed in this board.".to_string(),
        ));
    }

    let format = resolve_chosen_format(
        ctx.settings.allow_format_choice,
        form.body_format.as_deref(),
        ctx.settings.default_post_format,
    );
    let mut is_approved = eval.can_board(Some(&sess.identity), "post.bypass_approval", bid);
    let probation = ProbationPolicy::load(&state.pool).await?;
    if probation.should_hold_post(
        sess.user.post_count,
        sess.identity.is_staff || sess.identity.is_admin,
        &body_raw,
    ) {
        is_approved = false;
    }
    let guard_input = PostGuardInput {
        author_id: sess.user.user_id(),
        board_id: bid,
        topic_id: None,
        subject: title.clone(),
        body_raw: body_raw.clone(),
    };
    for plugin in state.plugins.plugins() {
        if state.is_plugin_enabled(plugin.metadata().id).await
            && let Ok(decision) = plugin.before_post_create(&guard_input).await
        {
            match decision {
                ModerationDecision::Allow => {}
                ModerationDecision::HoldForApproval { .. } => is_approved = false,
                ModerationDecision::Reject { user_message } => {
                    return Err(WebError::Forbidden(user_message));
                }
            }
        }
    }
    let slug = slugify(&title);

    let (topic, first_post) = ForumRepo::create_topic(
        &state.pool,
        CreateTopicInput {
            board_id: bid,
            prefix_id: chosen_prefix_id,
            author_id: sess.user.user_id(),
            author_name_snapshot: sess.user.display_name.clone(),
            title,
            slug: slug.clone(),
            body_raw: body_raw.clone(),
            body_format: format,
            is_approved,
            ip_addr: Some(IpNetwork::from(client_ip)),
            ts_config: ctx.settings.search_ts_config.clone(),
        },
    )
    .await?;

    if state.is_plugin_enabled("classifieds").await
        && let Ok(Some(cb)) =
            bw_plugins::classifieds::ClassifiedsRepo::get_board_config(&state.pool, bid).await
        && cb.enabled
    {
        let price_cents = match form.classified_price.as_deref() {
            Some(raw) => {
                bw_plugins::classifieds::parse_price_cents(raw).map_err(WebError::BadRequest)?
            }
            None => None,
        };
        let status = form
            .classified_status
            .as_deref()
            .and_then(bw_plugins::classifieds::normalize_status)
            .filter(|s| matches!(*s, "for_sale" | "want_to_buy"))
            .unwrap_or("for_sale");
        let currency = form
            .classified_currency
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&cb.default_currency);
        let expiry_days = form
            .classified_expiry_days
            .or(Some(cb.default_expiry_days))
            .filter(|&d| d > 0);
        let _ = bw_plugins::classifieds::ClassifiedsRepo::upsert_listing(
            &state.pool,
            bw_plugins::classifieds::UpsertListingInput {
                topic_id: TopicId(topic.id),
                board_id: bid,
                status,
                price_cents,
                currency,
                location: form.classified_location.as_deref().unwrap_or(""),
                item_condition: form.classified_condition.as_deref().unwrap_or(""),
                expires_in_days: expiry_days,
            },
        )
        .await;
    }

    let attach_ids = parse_id_list(form.attachment_ids.as_deref());
    let max_per_post = usize::try_from(ctx.settings.upload_max_per_post.max(1)).unwrap_or(10);
    if attach_ids.len() > max_per_post {
        return Err(WebError::BadRequest(format!(
            "A post may include at most {max_per_post} attachments."
        )));
    }
    if !attach_ids.is_empty() && eval.can_board(Some(&sess.identity), "attachment.upload", bid) {
        MediaRepo::attach_drafts_to_post(
            &state.pool,
            PostId(first_post.id),
            sess.user.user_id(),
            &attach_ids,
        )
        .await?;
    }
    MediaRepo::delete_draft(&state.pool, sess.user.user_id(), Some(bid), None).await?;
    finalize_post_html(&state, first_post.id, &body_raw, format).await;
    if let Some(ref raw_tags) = form.tags
        && !raw_tags.trim().is_empty()
    {
        let _ = TagRepo::sync_topic_tags(&state.pool, TopicId(topic.id), raw_tags).await;
    }
    let _ = BacklinkRepo::sync_for_post(
        &state.pool,
        PostId(first_post.id),
        TopicId(topic.id),
        &body_raw,
    )
    .await;

    if let Some(q) = form
        .poll_question
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && eval.can_board(Some(&sess.identity), "topic.create_poll", bid)
    {
        let choices: Vec<String> = form
            .poll_choices
            .as_deref()
            .unwrap_or("")
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        if choices.len() >= 2 {
            PollRepo::create_poll_for_topic(
                &state.pool,
                TopicId(topic.id),
                NewPollInput {
                    question: q,
                    author_id: Some(sess.user.user_id()),
                    max_votes: form.poll_max_votes.unwrap_or(1).max(1),
                    change_vote: form.poll_change_vote.is_some(),
                    hide_results_mode: form
                        .poll_hide_results_mode
                        .as_deref()
                        .unwrap_or("always_visible"),
                    guest_vote: false,
                    expires_in_days: form.poll_expires_days,
                    choices: &choices,
                },
            )
            .await?;
        }
    }

    if is_approved {
        let _ = state.live_tx.send(LiveEvent::BoardActivity {
            board_id: bid.0,
            topic_id: topic.id,
            post_id: first_post.id,
            author_id: Some(sess.user.id),
        });
        dispatch_post_notifications(
            &state,
            &ctx,
            sess.user.user_id(),
            &sess.user.display_name,
            bid,
            TopicId(topic.id),
            PostId(first_post.id),
            &body_raw,
            format,
            true,
        )
        .await;
        let topic_canon_url = format!(
            "{}{}",
            state.urls.public_url.trim_end_matches('/'),
            state
                .urls
                .url_for(&resource_path("topics", topic.id, &topic.slug))
        );
        enqueue_domain_event(
            &state,
            "topic.created",
            serde_json::json!({
                "topic_id": topic.id,
                "board_id": bid.0,
                "title": topic.title,
                "author_id": sess.user.id,
                "author_name": sess.user.display_name,
                "url": topic_canon_url,
            }),
        )
        .await;
        crate::plugin_ecosystem_handlers::maybe_enqueue_bluesky_crosspost(
            &state,
            &ctx,
            bid,
            TopicId(topic.id),
            &topic.title,
            &body_raw,
            &topic_canon_url,
        )
        .await;
        maybe_enqueue_ap_post_fanout(&state, bid, PostId(first_post.id)).await;
        if let Err(err) = bw_plugins::activity::ActivityRepo::rollup_daily(&state.pool, 1).await {
            tracing::warn!(error = %err, "failed to refresh daily activity rollup after topic create");
        }
        let _ = bw_plugins::activity::ActivityRepo::refresh_current_month(&state.pool).await;
        if state
            .config
            .search
            .backend
            .eq_ignore_ascii_case("meilisearch")
        {
            let _ = JobsRepo::enqueue(
                &state.pool,
                "search.upsert_post",
                serde_json::json!({ "post_id": first_post.id }),
                3,
                None,
                3,
            )
            .await;
        }
    } else {
        let _ = state.live_tx.send(LiveEvent::ModQueueUpdate {
            delta: 1,
            kind: "topic_approval".to_string(),
        });
    }

    Ok(Redirect::to(
        &state
            .urls
            .url_for(&resource_path("topics", topic.id, &slug)),
    )
    .into_response())
}

pub async fn reply_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Path(topic_id): Path<i64>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok((
            StatusCode::FOUND,
            [(header::LOCATION, state.urls.url_for("/login"))],
        )
            .into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let tid = TopicId(topic_id);
    let Some(topic) = ForumRepo::get_topic(&state.pool, tid).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    let ban = ForumRepo::get_topic_reply_ban(&state.pool, tid, sess.user.user_id()).await?;
    if !eval.can_reply_to_topic(
        Some(&sess.identity),
        BoardId(topic.board_id),
        topic.is_locked,
        ban.as_ref().map(|b| b.expires_at),
        Utc::now(),
    ) {
        return Err(WebError::Forbidden(
            "Cannot reply to this topic".to_string(),
        ));
    }
    let draft = MediaRepo::get_draft(&state.pool, sess.user.user_id(), None, Some(tid)).await?;
    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let theme_id = theme.id.clone();

    let can_upload_attachment = eval.can_board(
        Some(&sess.identity),
        "attachment.upload",
        BoardId(topic.board_id),
    );
    let toolbar_smileys = AdminRepo::list_smileys(&state.pool)
        .await
        .map(|list| load_toolbar_smileys_json(&state.urls, &list))
        .unwrap_or_default();

    let gif_picker_enabled = crate::v15_handlers::gif_picker_enabled(&state).await;
    let html = state.themes.load().render(
        &theme_id,
        "pages/composer.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Reply".to_string() },
            "theme": theme,
            "page_title": format!("Reply — {}", topic.title),
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "viewer_composer_mode": sess.user.composer_mode,
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "gif_picker_enabled": gif_picker_enabled,
            "can_upload_attachment": can_upload_attachment,
            "toolbar_smileys": toolbar_smileys,
            "existing_attachments": serde_json::json!([]),
            "edit_post_id": serde_json::Value::Null,
            "back_url": state.urls.url_for(&resource_path("topics", topic.id, &topic.slug)),
            "back_label": topic.title,
            "form_action": state.urls.url_for(&format!("/topics/{topic_id}/reply")),
            "show_title": false,
            "show_subject": true,
            "is_edit": false,
            "allow_format_choice": ctx.settings.allow_format_choice,
            "format_val": draft.as_ref().map_or("markdown", |d| d.body_format.as_str()),
            "subject_val": draft.as_ref().map_or("", |d| d.subject.as_str()),
            "body_val": draft.as_ref().map_or("", |d| d.body_raw.as_str()),
            "submit_label": "Post Reply",
            "error": serde_json::Value::Null,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn reply_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    ResolvedClientIp(client_ip): ResolvedClientIp,
    headers: HeaderMap,
    Path(topic_id): Path<i64>,
    axum::Form(form): axum::Form<ReplyForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let tid = TopicId(topic_id);
    let Some(topic) = ForumRepo::get_topic(&state.pool, tid).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    let bid = BoardId(topic.board_id);
    let ban = ForumRepo::get_topic_reply_ban(&state.pool, tid, sess.user.user_id()).await?;
    if !eval.can_reply_to_topic(
        Some(&sess.identity),
        bid,
        topic.is_locked,
        ban.as_ref().map(|b| b.expires_at),
        Utc::now(),
    ) {
        return Err(WebError::Forbidden(
            "You are not permitted to reply in this topic.".to_string(),
        ));
    }
    if bw_db::federation::FederationRepo::board_has_read_only_federated_subscription(
        &state.pool,
        bid,
    )
    .await
    .unwrap_or(false)
    {
        return Err(WebError::Forbidden(
            "Replies are disabled on read-only subscribed federated boards.".to_string(),
        ));
    }

    let body_raw = form.body_raw.trim().to_string();
    if body_raw.is_empty() {
        return Err(WebError::BadRequest(
            "Reply body cannot be empty.".to_string(),
        ));
    }

    let format = resolve_chosen_format(
        ctx.settings.allow_format_choice,
        form.body_format.as_deref(),
        ctx.settings.default_post_format,
    );
    let subject = form
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| format!("Re: {}", topic.title), ToOwned::to_owned);
    let mut is_approved = eval.can_board(Some(&sess.identity), "post.bypass_approval", bid);
    let probation = ProbationPolicy::load(&state.pool).await?;
    if probation.should_hold_post(
        sess.user.post_count,
        sess.identity.is_staff || sess.identity.is_admin,
        &body_raw,
    ) {
        is_approved = false;
    }
    let guard_input = PostGuardInput {
        author_id: sess.user.user_id(),
        board_id: bid,
        topic_id: Some(tid),
        subject: subject.clone(),
        body_raw: body_raw.clone(),
    };
    for plugin in state.plugins.plugins() {
        if state.is_plugin_enabled(plugin.metadata().id).await
            && let Ok(decision) = plugin.before_post_create(&guard_input).await
        {
            match decision {
                ModerationDecision::Allow => {}
                ModerationDecision::HoldForApproval { .. } => is_approved = false,
                ModerationDecision::Reject { user_message } => {
                    return Err(WebError::Forbidden(user_message));
                }
            }
        }
    }

    if !eval.can_moderate_board(&sess.identity, bid) {
        let slow_secs = SlowModeRepo::get_topic_slow_mode(&state.pool, tid).await?;
        if let Some(wait_secs) =
            SlowModeRepo::remaining_cooldown_secs(&state.pool, tid, sess.user.user_id(), slow_secs)
                .await?
        {
            return Err(WebError::TooManyRequests {
                retry_after: u64::try_from(wait_secs).unwrap_or(1),
                message: format!(
                    "Slow mode is active in this topic. Please wait {wait_secs}s before replying again."
                ),
            });
        }
    }

    let post = ForumRepo::create_reply(
        &state.pool,
        CreateReplyInput {
            topic_id: tid,
            author_id: sess.user.user_id(),
            author_name_snapshot: sess.user.display_name.clone(),
            subject,
            body_raw: body_raw.clone(),
            body_format: format,
            is_approved,
            ip_addr: Some(IpNetwork::from(client_ip)),
            ts_config: ctx.settings.search_ts_config.clone(),
        },
    )
    .await?;

    let attach_ids = parse_id_list(form.attachment_ids.as_deref());
    let max_per_post = usize::try_from(ctx.settings.upload_max_per_post.max(1)).unwrap_or(10);
    if attach_ids.len() > max_per_post {
        return Err(WebError::BadRequest(format!(
            "A post may include at most {max_per_post} attachments."
        )));
    }
    if !attach_ids.is_empty() && eval.can_board(Some(&sess.identity), "attachment.upload", bid) {
        MediaRepo::attach_drafts_to_post(
            &state.pool,
            PostId(post.id),
            sess.user.user_id(),
            &attach_ids,
        )
        .await?;
    }
    MediaRepo::delete_draft(&state.pool, sess.user.user_id(), None, Some(tid)).await?;
    finalize_post_html(&state, post.id, &body_raw, format).await;
    let _ = BacklinkRepo::sync_for_post(&state.pool, PostId(post.id), tid, &body_raw).await;

    if is_approved {
        let _ = state.live_tx.send(LiveEvent::TopicReply {
            topic_id: tid.0,
            board_id: bid.0,
            post_id: post.id,
            author_id: Some(sess.user.id),
            author_name: sess.user.display_name.clone(),
        });
        let _ = state.live_tx.send(LiveEvent::BoardActivity {
            board_id: bid.0,
            topic_id: tid.0,
            post_id: post.id,
            author_id: Some(sess.user.id),
        });
        dispatch_post_notifications(
            &state,
            &ctx,
            sess.user.user_id(),
            &sess.user.display_name,
            bid,
            tid,
            PostId(post.id),
            &body_raw,
            format,
            false,
        )
        .await;
        enqueue_domain_event(
            &state,
            "post.created",
            serde_json::json!({
                "post_id": post.id,
                "topic_id": tid.0,
                "board_id": bid.0,
                "author_id": sess.user.id,
                "author_name": sess.user.display_name,
                "url": format!("{}/posts/{}", state.urls.public_url, post.id),
            }),
        )
        .await;
        maybe_enqueue_ap_post_fanout(&state, bid, PostId(post.id)).await;
        if let Err(err) = bw_plugins::activity::ActivityRepo::rollup_daily(&state.pool, 1).await {
            tracing::warn!(error = %err, "failed to refresh daily activity rollup after reply create");
        }
        let _ = bw_plugins::activity::ActivityRepo::refresh_current_month(&state.pool).await;
        if state
            .config
            .search
            .backend
            .eq_ignore_ascii_case("meilisearch")
        {
            let _ = JobsRepo::enqueue(
                &state.pool,
                "search.upsert_post",
                serde_json::json!({ "post_id": post.id }),
                3,
                None,
                3,
            )
            .await;
        }
    } else {
        let _ = state.live_tx.send(LiveEvent::ModQueueUpdate {
            delta: 1,
            kind: "post_approval".to_string(),
        });
    }

    Ok(Redirect::to(&state.urls.url_for(&format!("/posts/{}", post.id))).into_response())
}

pub async fn edit_post_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Path(post_id): Path<i64>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok((
            StatusCode::FOUND,
            [(header::LOCATION, state.urls.url_for("/login"))],
        )
            .into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let Some(post) = ForumRepo::get_post(&state.pool, PostId(post_id)).await? else {
        return Err(WebError::NotFound("Post not found".to_string()));
    };
    let Some(topic) = ForumRepo::get_topic(&state.pool, TopicId(post.topic_id)).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    if !eval.can_edit_post(
        Some(&sess.identity),
        BoardId(post.board_id),
        post.author_id.map(UserId),
        topic.is_locked,
        post.created_at,
        None,
        Utc::now(),
    ) {
        return Err(WebError::Forbidden("Cannot edit this post".to_string()));
    }

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();

    let can_upload_attachment = eval.can_board(
        Some(&sess.identity),
        "attachment.upload",
        BoardId(post.board_id),
    );
    let toolbar_smileys = AdminRepo::list_smileys(&state.pool)
        .await
        .map(|list| load_toolbar_smileys_json(&state.urls, &list))
        .unwrap_or_default();
    let existing_attachments_vm: Vec<serde_json::Value> = MediaRepo::list_attachments_for_posts(
        &state.pool,
        &[PostId(post.id)],
    )
    .await
    .ok()
    .and_then(|mut m| m.remove(&PostId(post.id)))
    .unwrap_or_default()
    .into_iter()
    .map(|a| {
        serde_json::json!({
            "id": a.id,
            "filename": a.filename,
            "mime_type": a.mime_type,
            "size_label": human_size(a.size_bytes),
            "url": state.urls.url_for(&format!("/attachments/{}/{}", a.id, slugify(&a.filename))),
            "is_image": is_safe_raster_mime(&a.mime_type),
        })
    })
    .collect();

    let gif_picker_enabled = crate::v15_handlers::gif_picker_enabled(&state).await;
    let html = state.themes.load().render(
        &tid,
        "pages/composer.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Edit Post".to_string() },
            "theme": theme,
            "page_title": format!("Edit Post #{}", post.id),
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "viewer_composer_mode": sess.user.composer_mode,
            "unread_badge": ctx.unread_badge,
            "unread_pms_badge": ctx.unread_pms_badge,
            "unread_notifs_badge": ctx.unread_notifs_badge,
            "gif_picker_enabled": gif_picker_enabled,
            "can_upload_attachment": can_upload_attachment,
            "toolbar_smileys": toolbar_smileys,
            "existing_attachments": existing_attachments_vm,
            "edit_post_id": post.id,
            "back_url": state.urls.url_for(&format!("/posts/{}", post.id)),
            "back_label": topic.title,
            "form_action": state.urls.url_for(&format!("/posts/{post_id}/edit")),
            "show_title": false,
            "show_subject": true,
            "is_edit": true,
            "locked_format": post.body_format,
            "allow_format_choice": false,
            "subject_val": post.subject,
            "body_val": post.body_raw,
            "submit_label": "Save Changes",
            "error": serde_json::Value::Null,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn edit_post_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(post_id): Path<i64>,
    axum::Form(form): axum::Form<EditPostForm>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let Some(post) = ForumRepo::get_post(&state.pool, PostId(post_id)).await? else {
        return Err(WebError::NotFound("Post not found".to_string()));
    };
    let Some(topic) = ForumRepo::get_topic(&state.pool, TopicId(post.topic_id)).await? else {
        return Err(WebError::NotFound("Topic not found".to_string()));
    };
    if !eval.can_edit_post(
        Some(&sess.identity),
        BoardId(post.board_id),
        post.author_id.map(UserId),
        topic.is_locked,
        post.created_at,
        None,
        Utc::now(),
    ) {
        return Err(WebError::Forbidden("Cannot edit this post".to_string()));
    }

    let body_raw = form.body_raw.trim();
    if body_raw.is_empty() {
        return Err(WebError::BadRequest(
            "Post body cannot be empty.".to_string(),
        ));
    }

    let updated = ForumRepo::edit_post(
        &state.pool,
        PostId(post_id),
        sess.user.user_id(),
        &sess.user.display_name,
        form.subject.as_deref(),
        body_raw,
        form.edit_reason.as_deref().map(str::trim).unwrap_or(""),
        ctx.settings.edit_grace_seconds,
        &ctx.settings.search_ts_config,
    )
    .await?;

    let remove_ids = parse_id_list(form.remove_attachment_ids.as_deref());
    if !remove_ids.is_empty() {
        let purge_keys =
            MediaRepo::delete_post_attachments(&state.pool, PostId(updated.id), &remove_ids)
                .await?;
        for (sk, tk) in purge_keys {
            let _ = state.blob_store.delete(&sk).await;
            if let Some(thumb) = tk {
                let _ = state.blob_store.delete(&thumb).await;
            }
        }
    }

    let attach_ids = parse_id_list(form.attachment_ids.as_deref());
    let max_per_post = usize::try_from(ctx.settings.upload_max_per_post.max(1)).unwrap_or(10);
    if !attach_ids.is_empty()
        && eval.can_board(
            Some(&sess.identity),
            "attachment.upload",
            BoardId(post.board_id),
        )
    {
        let existing_count =
            MediaRepo::list_attachments_for_posts(&state.pool, &[PostId(updated.id)])
                .await
                .ok()
                .and_then(|m| m.get(&PostId(updated.id)).map(Vec::len))
                .unwrap_or(0);
        if existing_count + attach_ids.len() > max_per_post {
            return Err(WebError::BadRequest(format!(
                "A post may include at most {max_per_post} attachments."
            )));
        }
        MediaRepo::attach_drafts_to_post(
            &state.pool,
            PostId(updated.id),
            sess.user.user_id(),
            &attach_ids,
        )
        .await?;
    }

    let format = if updated.body_format == "smf_bbcode" {
        BodyFormat::SmfBbcode
    } else {
        BodyFormat::Markdown
    };
    let final_html = finalize_post_html(&state, updated.id, body_raw, format).await;
    let _ = BacklinkRepo::sync_for_post(
        &state.pool,
        PostId(updated.id),
        TopicId(updated.topic_id),
        body_raw,
    )
    .await;

    let _ = state.live_tx.send(LiveEvent::PostEdited {
        topic_id: updated.topic_id,
        board_id: updated.board_id,
        post_id: updated.id,
        editor_id: Some(sess.user.id),
        editor_name: sess.user.display_name.clone(),
    });

    let wants_json = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("application/json"));
    if wants_json {
        let mut display_html = vec![final_html];
        crate::v156_handlers::apply_mirrored_images_to_bodies(
            &state,
            ctx.settings.mirror_external_images,
            &mut display_html,
        )
        .await;
        let edited_label = updated.edited_at.map(|ts| fmt_time(ts).1);
        return Ok(Json(serde_json::json!({
            "ok": true,
            "post_id": updated.id,
            "body_html": display_html.pop().unwrap_or_default(),
            "edited_label": edited_label,
            "edit_reason": updated.edit_reason,
            "attachments_changed": !attach_ids.is_empty() || !remove_ids.is_empty(),
        }))
        .into_response());
    }

    Ok(Redirect::to(&state.urls.url_for(&format!("/posts/{post_id}"))).into_response())
}

pub async fn post_revisions_get(
    State(state): State<AppState>,
    Extension(nonce): Extension<CspNonce>,
    Extension(auth): Extension<AuthContext>,
    Path(post_id): Path<i64>,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Ok((
            StatusCode::FOUND,
            [(header::LOCATION, state.urls.url_for("/login"))],
        )
            .into_response());
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let Some(post) = ForumRepo::get_post(&state.pool, PostId(post_id)).await? else {
        return Err(WebError::NotFound("Post not found".to_string()));
    };
    let bid = BoardId(post.board_id);
    if !eval.can_board(Some(&sess.identity), "board.view", bid)
        || !(eval.can_board(Some(&sess.identity), "post.view_revisions", bid)
            || eval.can_board(Some(&sess.identity), "mod.edit_any", bid))
    {
        return Err(WebError::Forbidden(
            "Revision history access denied.".to_string(),
        ));
    }

    let revs = ForumRepo::list_post_revisions(&state.pool, PostId(post_id)).await?;
    let mut revs_vm: Vec<serde_json::Value> = Vec::with_capacity(revs.len());
    for (idx, r) in revs.iter().enumerate() {
        let newer_body = if idx == 0 {
            post.body_raw.as_str()
        } else {
            revs[idx - 1].body_raw.as_str()
        };
        let diff_lines: Vec<serde_json::Value> = compute_line_diff(&r.body_raw, newer_body)
            .into_iter()
            .map(|dl| match dl {
                DiffLine::Context(t) => {
                    serde_json::json!({ "kind": "ctx", "prefix": " ", "text": t })
                }
                DiffLine::Removed(t) => {
                    serde_json::json!({ "kind": "del", "prefix": "-", "text": t })
                }
                DiffLine::Added(t) => {
                    serde_json::json!({ "kind": "add", "prefix": "+", "text": t })
                }
            })
            .collect();
        revs_vm.push(serde_json::json!({
            "id": r.id,
            "editor_name": r.editor_name_snapshot,
            "body_raw": r.body_raw,
            "body_format": r.body_format,
            "edit_reason": r.edit_reason,
            "created_label": fmt_time(r.created_at).1,
            "diff_lines": diff_lines,
        }));
    }

    let theme = resolve_page_theme(&state, &ctx, &auth, None, None, None);
    let tid = theme.id.clone();
    let html = state.themes.load().render(
        &tid,
        "pages/post_revisions.html",
        serde_json::json!({
            "site": SiteChrome { name: ctx.settings.site_name, tagline: "Revision History".to_string() },
            "theme": theme,
            "page_title": format!("Revisions — Post #{post_id}"),
            "csp_nonce": nonce.0,
            "csrf_token": sess.csrf_token,
            "viewer_authenticated": true,
            "viewer_is_admin": sess.identity.is_admin,
            "viewer_composer_mode": sess.user.composer_mode,
            "unread_badge": ctx.unread_badge,
            "post_id": post_id,
            "post_url": state.urls.url_for(&format!("/posts/{post_id}")),
            "revisions": revs_vm,
        }),
    )?;
    Ok(Html(html).into_response())
}

pub async fn composer_preview_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<PreviewForm>,
) -> Result<Html<String>, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let mut att_records: Vec<AttachmentRecord> = Vec::new();
    let draft_ids = parse_id_list(form.attachment_ids.as_deref());
    if !draft_ids.is_empty()
        && let Ok(list) =
            MediaRepo::list_owned_draft_attachments(&state.pool, sess.user.user_id(), &draft_ids)
                .await
    {
        att_records.extend(list);
    }
    if let Some(pid) = form.post_id
        && let Ok(Some(post)) = ForumRepo::get_post(&state.pool, PostId(pid)).await
    {
        let ctx = load_viewer_context(&state, &auth).await?;
        if ctx
            .evaluator()
            .can_board(Some(&sess.identity), "board.view", BoardId(post.board_id))
            && let Ok(mut map) =
                MediaRepo::list_attachments_for_posts(&state.pool, &[PostId(pid)]).await
            && let Some(list) = map.remove(&PostId(pid))
        {
            att_records.extend(list);
        }
    }

    let format = if form.body_format.as_deref() == Some("smf_bbcode") {
        BodyFormat::SmfBbcode
    } else {
        BodyFormat::Markdown
    };
    let final_html =
        render_html_with_site_context(&state, &form.body_raw, format, &att_records).await;
    Ok(Html(final_html))
}

pub async fn post_quote_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(post_id): Path<i64>,
    Query(q): Query<QuoteQuery>,
) -> Result<Json<serde_json::Value>, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let Some(post) = ForumRepo::get_post(&state.pool, PostId(post_id)).await? else {
        return Err(WebError::NotFound("Post not found".to_string()));
    };
    let bid = BoardId(post.board_id);
    if !eval.can_board(Some(&sess.identity), "board.view", bid) {
        return Err(WebError::NotFound("Post not found".to_string()));
    }
    if post.deleted_at.is_some() || !post.is_approved {
        return Err(WebError::NotFound("Post not found".to_string()));
    }
    let src_fmt = if post.body_format == "smf_bbcode" {
        BodyFormat::SmfBbcode
    } else {
        BodyFormat::Markdown
    };
    let target_fmt = match q.format.as_deref() {
        Some("smf_bbcode") => BodyFormat::SmfBbcode,
        Some("markdown") => BodyFormat::Markdown,
        _ => ctx.settings.default_post_format,
    };
    let quote = format_single_quote(
        &post.author_name_snapshot,
        post.id,
        &post.body_raw,
        src_fmt,
        target_fmt,
    );
    Ok(Json(serde_json::json!({
        "post_id": post.id,
        "author": post.author_name_snapshot,
        "quote": quote,
    })))
}

pub async fn attachment_draft_delete(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(attachment_id): Path<i64>,
) -> Result<StatusCode, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, None)?;
    if let Some((sk, tk)) = MediaRepo::delete_owned_draft_attachment(
        &state.pool,
        sess.user.user_id(),
        AttachmentId(attachment_id),
    )
    .await?
    {
        let _ = state.blob_store.delete(&sk).await;
        if let Some(thumb) = tk {
            let _ = state.blob_store.delete(&thumb).await;
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn render_html_with_site_context(
    state: &AppState,
    body_raw: &str,
    format: BodyFormat,
    attachments: &[AttachmentRecord],
) -> String {
    let smiley_defs: Vec<SmileyDef> = AdminRepo::list_smileys(&state.pool)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|s| SmileyDef {
            code: s.code,
            filename: s.filename,
            description: s.description,
        })
        .collect();
    let att_map: HashMap<i64, AttachmentRef> = attachments
        .iter()
        .map(|a| {
            (
                a.id,
                AttachmentRef {
                    id: a.id,
                    filename: a.filename.clone(),
                    is_image: is_safe_raster_mime(&a.mime_type),
                    is_video: is_safe_video_mime(&a.mime_type),
                    is_audio: is_safe_audio_mime(&a.mime_type),
                    mime_type: a.mime_type.clone(),
                    has_thumbnail: a.thumbnail_key.is_some(),
                },
            )
        })
        .collect();
    let rendered = {
        let ctx = RenderContext {
            base_path: &state.urls.base_path,
            allow_http_images: false,
            smileys: &smiley_defs,
            post_attachments: &att_map,
            custom_renderer: None,
        };
        match format {
            BodyFormat::SmfBbcode => render_bbcode(body_raw, &ctx, &[]).html,
            BodyFormat::Markdown => render_markdown(body_raw, &ctx).html,
        }
    };
    if state.is_plugin_enabled("embeds").await {
        let opts = load_embed_options(state).await;
        bw_plugins::embeds::transform_rendered_html_with_options(&state.pool, &rendered, &opts)
            .await
    } else {
        rendered
    }
}

async fn finalize_post_html(
    state: &AppState,
    post_id: i64,
    body_raw: &str,
    format: BodyFormat,
) -> String {
    let attachments = MediaRepo::list_attachments_for_posts(&state.pool, &[PostId(post_id)])
        .await
        .ok()
        .and_then(|mut m| m.remove(&PostId(post_id)))
        .unwrap_or_default();
    let html = render_html_with_site_context(state, body_raw, format, &attachments).await;
    let _ = ForumRepo::update_post_html_cache(&state.pool, PostId(post_id), &html).await;
    crate::v156_handlers::enqueue_external_images_for_html(state, &html).await;
    html
}

pub(crate) async fn load_embed_options(state: &AppState) -> bw_plugins::embeds::EmbedOptions {
    let settings = bw_db::settings::SettingsRepo::load_all(&state.pool)
        .await
        .ok();
    let mode_raw = settings
        .as_ref()
        .map(|s| s.embeds_mode.as_str())
        .unwrap_or("cached_thumbnails");
    let mode = bw_plugins::embeds::EmbedMode::from_setting(mode_raw);
    let fetch_meta =
        bw_db::settings::SettingsRepo::get_raw(&state.pool, "plugin.embeds.fetch_metadata")
            .await
            .ok()
            .flatten()
            .and_then(|v| v.as_bool())
            .unwrap_or(mode != bw_plugins::embeds::EmbedMode::Offline);
    let x_fallback =
        bw_db::settings::SettingsRepo::get_raw(&state.pool, "plugin.embeds.x_fallback_enabled")
            .await
            .ok()
            .flatten()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
    let enabled_providers = settings
        .as_ref()
        .map(|s| {
            s.embeds_allowed_providers
                .split([',', ' ', ';'])
                .map(|p| p.trim().to_ascii_lowercase())
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let allow_social_iframes = settings
        .as_ref()
        .is_some_and(|s| s.embeds_allow_social_iframes);
    bw_plugins::embeds::EmbedOptions {
        mode,
        fetch_metadata: fetch_meta,
        x_fallback_enabled: x_fallback,
        x_fallback_base_url: None,
        enabled_providers,
        allow_social_iframes,
        base_path: state.urls.base_path.clone(),
        blob_store: Some(state.blob_store.clone()),
    }
}

pub async fn draft_save_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<DraftForm>,
) -> Result<Json<serde_json::Value>, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, form._csrf.as_deref())?;

    let fmt = if form.body_format.as_deref() == Some("smf_bbcode") {
        BodyFormat::SmfBbcode
    } else {
        BodyFormat::Markdown
    };
    let rec = MediaRepo::upsert_draft(
        &state.pool,
        sess.user.user_id(),
        form.board_id.map(BoardId),
        form.topic_id.map(TopicId),
        form.subject.as_deref().unwrap_or(""),
        form.body_raw.as_deref().unwrap_or(""),
        fmt,
    )
    .await?;

    Ok(Json(serde_json::json!({ "id": rec.id, "saved": true })))
}

pub async fn draft_delete(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Query(q): Query<DraftQuery>,
) -> Result<Json<serde_json::Value>, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, None)?;
    MediaRepo::delete_draft(
        &state.pool,
        sess.user.user_id(),
        q.board_id.map(BoardId),
        q.topic_id.map(TopicId),
    )
    .await?;
    Ok(Json(serde_json::json!({ "deleted": true })))
}

pub async fn attachment_upload_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, WebError> {
    let Some(ref sess) = auth.session else {
        return Err(WebError::Unauthorized(
            "Authentication required".to_string(),
        ));
    };
    verify_csrf(&state, &headers, sess, None)?;

    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let has_upload_perm = ctx
        .allowed_boards
        .iter()
        .any(|&bid| eval.can_board(Some(&sess.identity), "attachment.upload", bid))
        || eval.can_global(Some(&sess.identity), "pm.use");
    if !has_upload_perm {
        return Err(WebError::Forbidden(
            "Attachment uploads are not permitted.".to_string(),
        ));
    }

    let mut uploaded: Option<(String, bytes::Bytes)> = None;
    let mut poster_bytes: Option<bytes::Bytes> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| WebError::BadRequest(e.to_string()))?
    {
        if field.name() == Some("file") && uploaded.is_none() {
            let filename = field
                .file_name()
                .map_or_else(|| "upload.bin".to_string(), sanitize_filename);
            let bytes = field
                .bytes()
                .await
                .map_err(|e| WebError::BadRequest(e.to_string()))?;
            if bytes.is_empty() {
                return Err(WebError::BadRequest("Empty attachment upload".to_string()));
            }
            uploaded = Some((filename, bytes));
        } else if field.name() == Some("poster") && poster_bytes.is_none() {
            let bytes = field
                .bytes()
                .await
                .map_err(|e| WebError::BadRequest(e.to_string()))?;
            if !bytes.is_empty() {
                if bytes.len() > 256 * 1024 {
                    return Err(WebError::BadRequest(
                        "Video poster image exceeds 256 KB limit.".to_string(),
                    ));
                }
                poster_bytes = Some(bytes);
            }
        }
    }

    let Some((filename, bytes)) = uploaded else {
        return Err(WebError::BadRequest(
            "Missing 'file' multipart field".to_string(),
        ));
    };

    let detected_mime = detect_mime_from_magic(&filename, &bytes);
    // Enforce admin upload policy (`BP-047` / `BP-052`): allowed extensions + per-type size limits.
    let ext = filename
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let allowed_exts: Vec<String> = ctx
        .settings
        .upload_allowed_extensions
        .split([',', ' ', ';'])
        .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if !allowed_exts.is_empty() && !ext.is_empty() && !allowed_exts.iter().any(|e| e == &ext) {
        return Err(WebError::BadRequest(format!(
            "File extension '.{ext}' is not permitted by site upload policy."
        )));
    }
    let is_video = detected_mime.starts_with("video/");
    let is_audio = detected_mime.starts_with("audio/");
    if is_video && !ctx.settings.upload_video_enabled {
        return Err(WebError::Forbidden(
            "Video uploads are currently disabled by administrator policy.".to_string(),
        ));
    }
    if is_audio && !ctx.settings.upload_audio_enabled {
        return Err(WebError::Forbidden(
            "Audio uploads are currently disabled by administrator policy.".to_string(),
        ));
    }
    let max_mb = if is_video {
        ctx.settings.upload_video_max_mb
    } else if is_audio {
        ctx.settings.upload_audio_max_mb
    } else {
        ctx.settings.upload_max_mb
    };
    let max_bytes = usize::try_from(max_mb.max(1)).unwrap_or(10) * 1024 * 1024;
    if bytes.len() > max_bytes {
        return Err(WebError::BadRequest(format!(
            "Attachment exceeds the {max_mb} MB upload limit."
        )));
    }

    // Strip EXIF, GPS, XMP, and text metadata losslessly from JPEG/PNG/WebP uploads.
    let bytes = bytes::Bytes::from(strip_image_metadata(&detected_mime, &bytes));
    let mut sha = Sha256::new();
    sha.update(&bytes);
    let digest = sha.finalize().to_vec();
    let sha_hex = hex::encode(&digest);

    let rec = MediaRepo::create_draft_attachment(
        &state.pool,
        NewAttachmentInput {
            uploader_id: sess.user.user_id(),
            filename,
            mime_type: detected_mime,
            size_bytes: i64::try_from(bytes.len()).unwrap_or(0),
            sha256: digest,
            storage_key: attachment_storage_key(AttachmentId(0), &sha_hex),
            width: None,
            height: None,
            is_inline: false,
            is_avatar: false,
        },
    )
    .await?;

    state
        .blob_store
        .put(&rec.storage_key, bytes)
        .await
        .map_err(|e| WebError::Internal(e.to_string()))?;

    // Optional client-captured raw video frame poster (`BP-052`, zero FFmpeg):
    // validate raster magic bytes, strip EXIF, enforce <= 256 KB, store under thumbnail_key.
    let mut poster_url: Option<String> = None;
    if is_safe_video_mime(&rec.mime_type)
        && let Some(raw_poster) = poster_bytes
    {
        let poster_mime = detect_mime_from_magic("poster.jpg", &raw_poster);
        if is_safe_raster_mime(&poster_mime) {
            let clean_poster = bytes::Bytes::from(strip_image_metadata(&poster_mime, &raw_poster));
            if clean_poster.len() <= 256 * 1024 {
                let mut psha = Sha256::new();
                psha.update(&clean_poster);
                let phex = hex::encode(psha.finalize());
                let tkey = bw_core::blob::thumbnail_storage_key(AttachmentId(rec.id), &phex);
                state
                    .blob_store
                    .put(&tkey, clean_poster)
                    .await
                    .map_err(|e| WebError::Internal(e.to_string()))?;
                MediaRepo::set_attachment_thumbnail_key(&state.pool, AttachmentId(rec.id), &tkey)
                    .await?;
                poster_url = Some(
                    state
                        .urls
                        .url_for(&format!("/attachments/{}?thumb=1", rec.id)),
                );
            }
        }
    }

    let url = state.urls.url_for(&format!(
        "/attachments/{}/{}",
        rec.id,
        slugify(&rec.filename)
    ));
    let is_image = is_safe_raster_mime(&rec.mime_type);
    let is_video_out = is_safe_video_mime(&rec.mime_type);
    let is_audio_out = is_safe_audio_mime(&rec.mime_type);
    let size_label = human_size(rec.size_bytes);
    Ok((
        StatusCode::CREATED,
        Json(UploadedAttachmentJson {
            id: rec.id,
            filename: rec.filename,
            mime_type: rec.mime_type,
            size_bytes: rec.size_bytes,
            size_label,
            url,
            is_image,
            is_video: is_video_out,
            is_audio: is_audio_out,
            poster_url,
        }),
    )
        .into_response())
}

pub async fn attachment_download_by_id_get(
    state: State<AppState>,
    auth: Extension<AuthContext>,
    req_headers: HeaderMap,
    Path(id): Path<i64>,
    Query(q): Query<AttachmentDownloadQuery>,
) -> Result<Response, WebError> {
    serve_attachment(
        state,
        auth,
        req_headers,
        id,
        q.thumb.as_deref() == Some("1"),
    )
    .await
}

pub async fn attachment_download_with_name_get(
    state: State<AppState>,
    auth: Extension<AuthContext>,
    req_headers: HeaderMap,
    Path((id, _filename)): Path<(i64, String)>,
    Query(q): Query<AttachmentDownloadQuery>,
) -> Result<Response, WebError> {
    serve_attachment(
        state,
        auth,
        req_headers,
        id,
        q.thumb.as_deref() == Some("1"),
    )
    .await
}

async fn serve_attachment(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    req_headers: HeaderMap,
    attachment_id: i64,
    want_thumb: bool,
) -> Result<Response, WebError> {
    let Some(att) =
        MediaRepo::get_attachment_with_board(&state.pool, AttachmentId(attachment_id)).await?
    else {
        return Err(WebError::NotFound("Attachment not found".to_string()));
    };

    let ctx = load_viewer_context(&state, &auth).await?;
    let eval = ctx.evaluator();
    let viewer = auth.session.as_ref().map(|s| &s.identity);

    let mut force_private_cache = !state.allow_guest_access.load(Ordering::Relaxed);
    let mut viewer_can_inline = is_safe_inline_mime(&att.mime_type);
    if let Some(bid) = att.board_id {
        if att.post_deleted_at.is_some() || att.post_is_approved != Some(true) {
            return Err(WebError::NotFound("Attachment not found".to_string()));
        }
        let board_id = BoardId(bid);
        if !eval.can_board(viewer, "board.view", board_id) {
            return Err(WebError::NotFound("Attachment not found".to_string()));
        }
        let can_inline = is_safe_inline_mime(&att.mime_type)
            && eval.can_board(viewer, "attachment.view_inline", board_id);
        viewer_can_inline = can_inline;
        let can_dl = eval.can_board(viewer, "attachment.download", board_id);
        if !can_dl && !can_inline {
            return Err(WebError::Forbidden(
                "Attachment download denied.".to_string(),
            ));
        }
    } else if let Some(pm_mid) = att.pm_message_id {
        // Strict PM attachment fence (`BP-058`): must be active participant AND `pm_mid > joined_at_pm_id`.
        let Some(v) = viewer else {
            return Err(WebError::NotFound("Attachment not found".to_string()));
        };
        if !MediaRepo::can_user_access_pm_attachment(&state.pool, pm_mid, v.id).await? {
            return Err(WebError::NotFound("Attachment not found".to_string()));
        }
        force_private_cache = true;
    } else {
        // Draft unattached attachment: only visible to uploader
        let is_owner = viewer.is_some_and(|v| Some(v.id.0) == att.uploader_id);
        if !is_owner {
            return Err(WebError::NotFound("Attachment not found".to_string()));
        }
        force_private_cache = true;
    }

    // Serve thumbnail/poster when `?thumb=1` is requested and `thumbnail_key` exists (`BP-052`).
    if want_thumb && let Some(ref thumb_key) = att.thumbnail_key {
        let mut t_headers = HeaderMap::new();
        t_headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        if !state.allow_guest_access.load(Ordering::Relaxed) {
            t_headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            t_headers.insert(header::VARY, HeaderValue::from_static("Cookie"));
        }
        if let Ok(Some(presigned)) = state
            .blob_store
            .presign_get(thumb_key, std::time::Duration::from_secs(300), None)
            .await
        {
            return Ok((
                StatusCode::FOUND,
                [
                    (header::LOCATION, presigned),
                    (header::CACHE_CONTROL, "private, no-store".to_string()),
                ],
            )
                .into_response());
        }
        if let Some(tbytes) = state
            .blob_store
            .get(thumb_key)
            .await
            .map_err(|e| WebError::Internal(e.to_string()))?
        {
            let tmime = detect_mime_from_magic("thumb.webp", &tbytes);
            if is_safe_raster_mime(&tmime)
                && let Ok(hv) = HeaderValue::from_str(&tmime)
            {
                t_headers.insert(header::CONTENT_TYPE, hv);
            }
            return Ok((StatusCode::OK, t_headers, tbytes).into_response());
        }
    }

    let _ = MediaRepo::increment_download_count(&state.pool, AttachmentId(att.id)).await;

    let mut headers = HeaderMap::new();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));

    let safe_name = sanitize_filename(&att.filename);

    if viewer_can_inline {
        if let Ok(hv) = HeaderValue::from_str(&att.mime_type) {
            headers.insert(header::CONTENT_TYPE, hv);
        }
        if let Ok(hv) = HeaderValue::from_str(&format!("inline; filename=\"{safe_name}\"")) {
            headers.insert(header::CONTENT_DISPOSITION, hv);
        }
    } else {
        // Enforce strict attachment download + sandbox CSP for SVG, HTML, XML, archives, PDFs, etc.
        if let Ok(hv) = HeaderValue::from_str(&att.mime_type) {
            headers.insert(header::CONTENT_TYPE, hv);
        }
        if let Ok(hv) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\"")) {
            headers.insert(header::CONTENT_DISPOSITION, hv);
        }
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; sandbox"),
        );
    }

    if force_private_cache {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        headers.insert(header::VARY, HeaderValue::from_static("Cookie"));
    }

    let x_accel = state.config.storage.x_accel_prefix.trim();
    if !x_accel.is_empty() {
        let accel_path = format!("{}/{}", x_accel.trim_end_matches('/'), att.storage_key);
        if let Ok(hv) = HeaderValue::from_str(&accel_path) {
            headers.insert("x-accel-redirect", hv);
            return Ok((StatusCode::OK, headers, axum::body::Body::empty()).into_response());
        }
    }

    let disp = if viewer_can_inline {
        format!("inline; filename=\"{safe_name}\"")
    } else {
        format!("attachment; filename=\"{safe_name}\"")
    };
    if let Ok(Some(presigned)) = state
        .blob_store
        .presign_get(
            &att.storage_key,
            std::time::Duration::from_secs(300),
            Some(&disp),
        )
        .await
    {
        return Ok((
            StatusCode::FOUND,
            [
                (header::LOCATION, presigned),
                (header::CACHE_CONTROL, "private, no-store".to_string()),
            ],
        )
            .into_response());
    }

    // Zero-full-RAM chunked byte-range streaming (`BP-052`) via `BlobStore::size` + `get_range`.
    if let Some(range_hdr) = req_headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        let Some(total_u64) = state
            .blob_store
            .size(&att.storage_key)
            .await
            .map_err(|e| WebError::Internal(e.to_string()))?
        else {
            return Err(WebError::NotFound("Attachment file missing".to_string()));
        };
        let total = usize::try_from(total_u64).unwrap_or(usize::MAX);
        if let Some((start, end)) = parse_single_byte_range(range_hdr, total) {
            // Cap single streamed range window to 4 MiB so open-ended `bytes=0-` video seeks never
            // buffer a huge MP4 into RAM all at once.
            const MAX_STREAM_CHUNK: usize = 4 * 1024 * 1024;
            let capped_end = end.min(start.saturating_add(MAX_STREAM_CHUNK - 1));
            let Some((slice, actual_total)) = state
                .blob_store
                .get_range(&att.storage_key, start as u64, capped_end as u64)
                .await
                .map_err(|e| WebError::Internal(e.to_string()))?
            else {
                return Err(WebError::NotFound("Attachment file missing".to_string()));
            };
            let actual_end = start.saturating_add(slice.len().saturating_sub(1));
            if let Ok(hv) =
                HeaderValue::from_str(&format!("bytes {start}-{actual_end}/{actual_total}"))
            {
                headers.insert(header::CONTENT_RANGE, hv);
            }
            if let Ok(hv) = HeaderValue::from_str(&slice.len().to_string()) {
                headers.insert(header::CONTENT_LENGTH, hv);
            }
            return Ok((StatusCode::PARTIAL_CONTENT, headers, slice).into_response());
        }
        if let Ok(hv) = HeaderValue::from_str(&format!("bytes */{total_u64}")) {
            headers.insert(header::CONTENT_RANGE, hv);
        }
        return Ok((
            StatusCode::RANGE_NOT_SATISFIABLE,
            headers,
            axum::body::Body::empty(),
        )
            .into_response());
    }

    let Some(bytes) = state
        .blob_store
        .get(&att.storage_key)
        .await
        .map_err(|e| WebError::Internal(e.to_string()))?
    else {
        return Err(WebError::NotFound("Attachment file missing".to_string()));
    };

    Ok((StatusCode::OK, headers, bytes).into_response())
}

pub async fn avatar_get(
    State(state): State<AppState>,
    Path(user_id): Path<i64>,
) -> Result<Response, WebError> {
    let Some(att) = MediaRepo::get_avatar_attachment(&state.pool, UserId(user_id)).await? else {
        return Err(WebError::NotFound("Avatar not found".to_string()));
    };
    if !is_safe_raster_mime(&att.mime_type) {
        return Err(WebError::Forbidden(
            "Disallowed avatar MIME type".to_string(),
        ));
    }
    if let Ok(Some(presigned)) = state
        .blob_store
        .presign_get(&att.storage_key, std::time::Duration::from_secs(300), None)
        .await
    {
        return Ok((
            StatusCode::FOUND,
            [
                (header::LOCATION, presigned),
                (header::CACHE_CONTROL, "private, no-store".to_string()),
            ],
        )
            .into_response());
    }
    let Some(bytes) = state
        .blob_store
        .get(&att.storage_key)
        .await
        .map_err(|e| WebError::Internal(e.to_string()))?
    else {
        return Err(WebError::NotFound("Avatar blob missing".to_string()));
    };

    let mut headers = HeaderMap::new();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if !state.allow_guest_access.load(Ordering::Relaxed) {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        headers.insert(header::VARY, HeaderValue::from_static("Cookie"));
    }
    if let Ok(hv) = HeaderValue::from_str(&att.mime_type) {
        headers.insert(header::CONTENT_TYPE, hv);
    }
    Ok((StatusCode::OK, headers, bytes).into_response())
}

fn resolve_chosen_format(
    allow_choice: bool,
    requested: Option<&str>,
    default_fmt: BodyFormat,
) -> BodyFormat {
    if !allow_choice {
        return default_fmt;
    }
    match requested {
        Some("smf_bbcode") => BodyFormat::SmfBbcode,
        Some("markdown") => BodyFormat::Markdown,
        _ => default_fmt,
    }
}

fn parse_id_list(raw: Option<&str>) -> Vec<AttachmentId> {
    let Some(s) = raw else {
        return Vec::new();
    };
    s.split(',')
        .filter_map(|p| p.trim().parse::<i64>().ok())
        .map(AttachmentId)
        .collect()
}

pub(crate) fn is_safe_raster_mime(mime: &str) -> bool {
    matches!(
        mime.trim().to_ascii_lowercase().as_str(),
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    )
}

pub(crate) fn is_safe_audio_mime(mime: &str) -> bool {
    matches!(
        mime.trim().to_ascii_lowercase().as_str(),
        "audio/mpeg"
            | "audio/ogg"
            | "audio/wav"
            | "audio/mp4"
            | "audio/webm"
            | "audio/flac"
            | "audio/x-flac"
            | "audio/aac"
    )
}

pub(crate) fn is_safe_video_mime(mime: &str) -> bool {
    matches!(
        mime.trim().to_ascii_lowercase().as_str(),
        "video/mp4" | "video/webm" | "video/ogg"
    )
}

pub(crate) fn is_safe_inline_mime(mime: &str) -> bool {
    is_safe_raster_mime(mime) || is_safe_audio_mime(mime) || is_safe_video_mime(mime)
}

fn parse_single_byte_range(header_val: &str, total: usize) -> Option<(usize, usize)> {
    if total == 0 {
        return None;
    }
    let spec = header_val.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start_str, end_str) = spec.split_once('-')?;
    let start_str = start_str.trim();
    let end_str = end_str.trim();

    if start_str.is_empty() {
        let suffix: usize = end_str.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }

    let start: usize = start_str.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_str.is_empty() {
        total - 1
    } else {
        let parsed_end: usize = end_str.parse().ok()?;
        if parsed_end < start {
            return None;
        }
        parsed_end.min(total - 1)
    };
    Some((start, end))
}

fn detect_mime_from_magic(filename: &str, data: &[u8]) -> String {
    if let Some(kind) = infer::get(data) {
        return kind.mime_type().to_string();
    }
    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".svg") {
        "image/svg+xml".to_string()
    } else if lower.ends_with(".html") || lower.ends_with(".htm") {
        "text/html; charset=utf-8".to_string()
    } else if lower.ends_with(".txt") || lower.ends_with(".log") {
        "text/plain; charset=utf-8".to_string()
    } else {
        "application/octet-stream".to_string()
    }
}

fn sanitize_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !c.is_control() && c != '"' && c != '\'' && c != '\\' && c != '/' && c != ';')
        .take(120)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "download.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_post_notifications(
    state: &AppState,
    ctx: &crate::forum_handlers::ViewerContext,
    actor_id: UserId,
    actor_name: &str,
    board_id: BoardId,
    topic_id: TopicId,
    post_id: PostId,
    body_raw: &str,
    format: BodyFormat,
    is_new_topic: bool,
) {
    let eval = ctx.evaluator();
    let mut notified: std::collections::HashSet<UserId> = std::collections::HashSet::new();

    // 1. @mention notifications (strictly verify board.view on recipient so private boards never leak)
    let mentions = {
        let rc = RenderContext::default();
        match format {
            BodyFormat::Markdown => render_markdown(body_raw, &rc).mentions,
            BodyFormat::SmfBbcode => render_bbcode(body_raw, &rc, &[]).mentions,
        }
    };
    for username in mentions {
        let Ok(Some(target)) = UserRepo::find_by_username_ci(&state.pool, &username).await else {
            continue;
        };
        let target_id = target.user_id();
        if target_id == actor_id || !notified.insert(target_id) {
            continue;
        }
        let Ok(Some(target_identity)) =
            RbacRepo::load_viewer_identity(&state.pool, target_id).await
        else {
            continue;
        };
        if !eval.can_board(Some(&target_identity), "board.view", board_id) {
            continue;
        }
        let _ = NotificationRepo::create_notification(
            &state.pool,
            target_id,
            "mention",
            Some(actor_id),
            "post",
            post_id.0,
            serde_json::json!({ "actor_name": actor_name, "topic_id": topic_id.0 }),
        )
        .await;
        let _ = state.live_tx.send(LiveEvent::UserAlert {
            user_id: target_id.0,
            kind: "mention".to_string(),
            title: format!("{actor_name} mentioned you"),
            url: state.urls.url_for(&format!("/posts/{}", post_id.0)),
        });
    }

    // 2. Watched topic reply / watched board new topic notifications
    if is_new_topic {
        if let Ok(subs) =
            WatchRepo::list_board_subscribers_for_notify(&state.pool, board_id, actor_id).await
        {
            for uid in subs {
                if !notified.insert(uid) {
                    continue;
                }
                let Ok(Some(ident)) = RbacRepo::load_viewer_identity(&state.pool, uid).await else {
                    continue;
                };
                if !eval.can_board(Some(&ident), "board.view", board_id) {
                    continue;
                }
                let _ = NotificationRepo::create_notification(
                    &state.pool,
                    uid,
                    "new_topic_in_watched_board",
                    Some(actor_id),
                    "post",
                    post_id.0,
                    serde_json::json!({ "actor_name": actor_name, "topic_id": topic_id.0 }),
                )
                .await;
                let _ = state.live_tx.send(LiveEvent::UserAlert {
                    user_id: uid.0,
                    kind: "alert".to_string(),
                    title: format!("{actor_name} started a new topic"),
                    url: state.urls.url_for(&format!("/posts/{}", post_id.0)),
                });
            }
        }
    } else if let Ok(subs) =
        WatchRepo::list_topic_subscribers_for_notify(&state.pool, topic_id, actor_id).await
    {
        for uid in subs {
            if !notified.insert(uid) {
                continue;
            }
            let Ok(Some(ident)) = RbacRepo::load_viewer_identity(&state.pool, uid).await else {
                continue;
            };
            if !eval.can_board(Some(&ident), "board.view", board_id) {
                continue;
            }
            let _ = NotificationRepo::create_notification(
                &state.pool,
                uid,
                "reply_to_watched_topic",
                Some(actor_id),
                "post",
                post_id.0,
                serde_json::json!({ "actor_name": actor_name, "topic_id": topic_id.0 }),
            )
            .await;
            let _ = state.live_tx.send(LiveEvent::UserAlert {
                user_id: uid.0,
                kind: "alert".to_string(),
                title: format!("{actor_name} replied to a watched topic"),
                url: state.urls.url_for(&format!("/posts/{}", post_id.0)),
            });
        }
    }
}
