//! Background PostgreSQL `jobs` worker loop (`FOR UPDATE SKIP LOCKED`), stale-lock reaper,
//! email/webhook execution, and scheduled maintenance rollups.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use bw_core::types::{BoardId, PostId, TopicId, UserId};
use bw_db::jobs::{JobRecord, JobsRepo};
use bw_db::settings::SettingsRepo;
use bw_db::v14::AutoLockRepo;
use bw_db::v159_admin::AdminControlRepo;
use bw_plugins::activity::ActivityRepo;
use sqlx::PgPool;

use crate::ecosystem_handlers::deliver_ap_activity;
use crate::mailer::SmtpMailer;
use crate::search_backend::sync_post_to_meilisearch;
use crate::state::AppState;
use crate::wave2_handlers::build_user_data_export_zip;
use crate::webhooks::{WEBHOOK_RETRY_DELAYS_SECS, dispatch_webhook_delivery};

pub async fn run_job_worker_loop(state: AppState) {
    let worker_id = format!("bw-worker-{}", std::process::id());
    let mailer = SmtpMailer::new(state.config.smtp.clone());

    // Backfill recent 30 days + all-time monthly/heatmap history on first run,
    // and capture an initial online presence sample immediately on startup.
    if let Err(err) = ActivityRepo::ensure_history_backfilled(&state.pool).await {
        tracing::warn!(error = %err, "initial activity history backfill failed");
    }
    let init_track_guests = SettingsRepo::load_all(&state.pool)
        .await
        .is_ok_and(|s| s.activity_track_guests);
    if let Err(err) = ActivityRepo::record_sample(&state.pool, init_track_guests).await {
        tracing::warn!(error = %err, "initial online presence sample failed");
    }

    while !state.shutting_down.load(Ordering::Relaxed) {
        match JobsRepo::claim_next(&state.pool, &worker_id).await {
            Ok(Some(job)) => {
                execute_claimed_job(&state, &mailer, job).await;
                continue;
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(error = %err, "failed to poll background jobs queue");
            }
        }

        // Claim and execute due PostgreSQL-coordinated scheduled maintenance tasks (`FOR UPDATE SKIP LOCKED`).
        match AdminControlRepo::claim_due_scheduled_task(&state.pool, &worker_id).await {
            Ok(Some(task)) => {
                let started = Instant::now();
                let outcome = execute_scheduled_task_key(&state, &task.task_key).await;
                let elapsed_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                let res_ref = match &outcome {
                    Ok(_) => Ok(()),
                    Err(e) => Err(e.as_str()),
                };
                if let Err(err) = AdminControlRepo::complete_scheduled_task(
                    &state.pool,
                    &task.task_key,
                    elapsed_ms,
                    res_ref,
                )
                .await
                {
                    tracing::warn!(task_key = %task.task_key, error = %err, "failed to finalize scheduled task");
                }
                continue;
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(error = %err, "failed to poll scheduled_tasks registry");
            }
        }

        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Executes a named built-in recurring maintenance task (used by both the worker loop and Admin Run Now).
pub async fn execute_scheduled_task_key(
    state: &AppState,
    task_key: &str,
) -> Result<String, String> {
    let settings = SettingsRepo::load_all(&state.pool)
        .await
        .map_err(|e| e.to_string())?;
    match task_key {
        "reap_stale_locks_and_autolock" => {
            let reaped = JobsRepo::reap_stale_locks(&state.pool, 300)
                .await
                .map_err(|e| e.to_string())?;
            let locked = AutoLockRepo::lock_due_topics(&state.pool)
                .await
                .map_err(|e| e.to_string())?;
            Ok(format!(
                "Reaped {reaped} stale locks; auto-locked {locked} due topic(s)."
            ))
        }
        "presence_sample" => {
            let sample = ActivityRepo::record_sample(&state.pool, settings.activity_track_guests)
                .await
                .map_err(|e| e.to_string())?;
            let total = sample.members_online + sample.guests_online + sample.spiders_online;
            Ok(format!("Recorded online presence sample (total={total})."))
        }
        "activity_rollups" => {
            ActivityRepo::rollup_daily(&state.pool, 2)
                .await
                .map_err(|e| e.to_string())?;
            ActivityRepo::refresh_current_month(&state.pool)
                .await
                .map_err(|e| e.to_string())?;
            ActivityRepo::rebuild_heatmap(&state.pool)
                .await
                .map_err(|e| e.to_string())?;
            Ok("Refreshed daily activity rollups, current month, and 7x24 heatmap.".to_string())
        }
        "prune_auth_and_drafts" => {
            let pruned = JobsRepo::prune_expired_auth_state(&state.pool)
                .await
                .map_err(|e| e.to_string())?;
            let mut orphan_count = 0usize;
            if let Ok(keys) = JobsRepo::prune_abandoned_attachments(&state.pool, 24).await {
                orphan_count = keys.len();
                for (sk, tk) in keys {
                    let _ = state.blob_store.delete(&sk).await;
                    if let Some(thumb) = tk {
                        let _ = state.blob_store.delete(&thumb).await;
                    }
                }
            }
            Ok(format!(
                "Pruned expired auth/draft rows ({pruned:?}) and {orphan_count} orphan draft attachment(s)."
            ))
        }
        "prune_jobs_history" => {
            let (c, d) = AdminControlRepo::prune_jobs_history(
                &state.pool,
                settings.jobs_completed_retention_days,
                settings.jobs_dead_retention_days,
            )
            .await
            .map_err(|e| e.to_string())?;
            Ok(format!("Pruned {c} completed and {d} dead job(s)."))
        }
        "prune_expired_exports" => {
            let keys = AdminControlRepo::prune_expired_exports(&state.pool)
                .await
                .map_err(|e| e.to_string())?;
            let count = keys.len();
            for k in keys {
                let _ = state.blob_store.delete(&k).await;
            }
            Ok(format!("Pruned {count} expired user data export ZIP(s)."))
        }
        "enforce_cache_budgets" => {
            // LRU eviction for external image mirror cache & embed thumbnail cache
            let mirror_evicted = evict_external_image_cache_over_budget(
                state,
                settings.mirror_storage_budget_mb * 1024 * 1024,
            )
            .await;
            let embed_evicted = evict_embed_thumbnails_over_budget(
                state,
                settings.embeds_thumbnail_budget_mb * 1024 * 1024,
            )
            .await;
            Ok(format!(
                "LRU cache enforcement complete (mirror_evicted={mirror_evicted}, embed_thumb_evicted={embed_evicted})."
            ))
        }
        "prune_subscribed_federated" => {
            // Enforces per-board retention caps for subscribed federated boards (BP-061).
            let pruned = prune_subscribed_board_retention(&state.pool).await;
            Ok(format!("Pruned {pruned} aged remote federated topic(s)."))
        }
        "db_analyze_tables" => {
            let n = AdminControlRepo::run_safe_analyze(&state.pool)
                .await
                .map_err(|e| e.to_string())?;
            Ok(format!(
                "Ran non-blocking ANALYZE on {n} high-churn PostgreSQL tables."
            ))
        }
        "prune_old_read_notifications" => {
            let n = AdminControlRepo::prune_old_read_notifications(
                &state.pool,
                settings.notifications_read_retention_days,
            )
            .await
            .map_err(|e| e.to_string())?;
            Ok(format!("Pruned {n} read notification(s)."))
        }
        "purge_old_recycle_bin" => {
            let n = AdminControlRepo::purge_old_recycle_bin_topics(
                &state.pool,
                settings.recycle_bin_retention_days,
            )
            .await
            .map_err(|e| e.to_string())?;
            Ok(format!("Hard-purged {n} aged Recycle Bin topic(s)."))
        }
        "rss_importer_poll" => crate::plugin_ecosystem_handlers::poll_due_rss_feeds(state).await,
        "classifieds_expiry_sweep" => {
            crate::plugin_verticals_handlers::sweep_classifieds_expiries(state).await
        }
        other => Err(format!("Unknown scheduled task key '{other}'")),
    }
}

async fn evict_external_image_cache_over_budget(state: &AppState, budget_bytes: i64) -> usize {
    let total: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(byte_size), 0)::bigint FROM external_image_cache WHERE status = 'ok'",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or(0);
    if total <= budget_bytes {
        return 0;
    }
    let mut excess = total - budget_bytes;
    let rows: Vec<(Vec<u8>, Option<String>, i64)> = sqlx::query_as(
        "SELECT url_hash, blob_key, byte_size
         FROM external_image_cache
         WHERE status = 'ok'
         ORDER BY last_accessed_at ASC
         LIMIT 200",
    )
    .fetch_all(&state.pool)
    .await
    .unwrap_or_default();
    let mut evicted = 0usize;
    for (hash, blob_key, sz) in rows {
        if excess <= 0 {
            break;
        }
        let _ = sqlx::query("DELETE FROM external_image_cache WHERE url_hash = $1")
            .bind(&hash)
            .execute(&state.pool)
            .await;
        if let Some(k) = blob_key {
            let _ = state.blob_store.delete(&k).await;
        }
        excess -= sz.max(1);
        evicted += 1;
    }
    evicted
}

async fn evict_embed_thumbnails_over_budget(state: &AppState, budget_bytes: i64) -> usize {
    let Ok(total) = sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(SUM(thumbnail_byte_size), 0)::bigint
         FROM plg_embeds_cache
         WHERE thumbnail_key IS NOT NULL AND thumbnail_key <> ''",
    )
    .fetch_one(&state.pool)
    .await
    else {
        return 0;
    };
    if total <= budget_bytes {
        return 0;
    }
    let mut excess = total - budget_bytes;
    let Ok(rows) = sqlx::query_as::<_, (Vec<u8>, String, i64)>(
        "SELECT url_hash, thumbnail_key, thumbnail_byte_size
         FROM plg_embeds_cache
         WHERE thumbnail_key IS NOT NULL AND thumbnail_key <> ''
         ORDER BY last_accessed_at ASC
         LIMIT 200",
    )
    .fetch_all(&state.pool)
    .await
    else {
        return 0;
    };
    let mut evicted = 0usize;
    for (hash, key, sz) in rows {
        if excess <= 0 {
            break;
        }
        let _ = sqlx::query(
            "UPDATE plg_embeds_cache SET thumbnail_key = NULL, thumbnail_byte_size = 0 WHERE url_hash = $1",
        )
        .bind(&hash)
        .execute(&state.pool)
        .await;
        let _ = state.blob_store.delete(&key).await;
        excess -= sz.max(1);
        evicted += 1;
    }
    evicted
}

async fn prune_subscribed_board_retention(pool: &PgPool) -> u64 {
    let Ok(subs) = sqlx::query_as::<_, (i64, i32)>(
        "SELECT board_id, max_retained_topics FROM ap_board_subscriptions WHERE max_retained_topics > 0",
    )
    .fetch_all(pool)
    .await
    else {
        return 0;
    };
    let mut total = 0u64;
    for (board_id, cap) in subs {
        if let Ok(r) = sqlx::query(
            "DELETE FROM topics
             WHERE id IN (
                SELECT id FROM topics
                WHERE board_id = $1 AND is_federated = TRUE
                ORDER BY last_post_at DESC, id DESC
                OFFSET $2
             )",
        )
        .bind(board_id)
        .bind(i64::from(cap))
        .execute(pool)
        .await
        {
            total += r.rows_affected();
        }
    }
    total
}

pub async fn execute_claimed_job(state: &AppState, mailer: &SmtpMailer, job: JobRecord) {
    let res: Result<(), String> = match job.kind.as_str() {
        "webhook.deliver" => {
            let webhook_id = job
                .payload
                .get("webhook_id")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let delivery_id = job
                .payload
                .get("delivery_id")
                .and_then(|v| v.as_str())
                .unwrap_or("delivery");
            let event = job
                .payload
                .get("event")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let envelope = job
                .payload
                .get("envelope")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            dispatch_webhook_delivery(
                state,
                webhook_id,
                delivery_id,
                event,
                &envelope,
                job.attempts,
            )
            .await
        }
        "mail.send" => {
            let to = job.payload.get("to").and_then(|v| v.as_str()).unwrap_or("");
            let subject = job
                .payload
                .get("subject")
                .and_then(|v| v.as_str())
                .unwrap_or("Boardwright Notification");
            let body = job
                .payload
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            mailer
                .send_plain_email(to, subject, body)
                .await
                .map_err(|e| e.to_string())
        }
        "storage.delete_blob" => {
            if let Some(k) = job.payload.get("storage_key").and_then(|v| v.as_str())
                && let Err(e) = state.blob_store.delete(k).await
            {
                Err(e.to_string())
            } else {
                Ok(())
            }
        }
        "activity.rollup" => {
            let days = job
                .payload
                .get("days")
                .and_then(|v| v.as_i64())
                .and_then(|d| i32::try_from(d).ok())
                .unwrap_or(30);
            ActivityRepo::rollup_daily(&state.pool, days)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        }
        "activity.rebuild_history" => ActivityRepo::rebuild_all_history(&state.pool)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string()),
        "activity.sample" => {
            let track_guests = SettingsRepo::load_all(&state.pool)
                .await
                .is_ok_and(|s| s.activity_track_guests);
            ActivityRepo::record_sample(&state.pool, track_guests)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        }
        "maintenance.prune" => match JobsRepo::prune_expired_auth_state(&state.pool).await {
            Err(e) => Err(e.to_string()),
            Ok(_) => {
                if let Ok(keys) = JobsRepo::prune_abandoned_attachments(&state.pool, 24).await {
                    for (sk, tk) in keys {
                        let _ = state.blob_store.delete(&sk).await;
                        if let Some(thumb) = tk {
                            let _ = state.blob_store.delete(&thumb).await;
                        }
                    }
                }
                Ok(())
            }
        },
        "user.export_data" => {
            let export_id = job
                .payload
                .get("export_id")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let user_id = job
                .payload
                .get("user_id")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            if export_id <= 0 || user_id <= 0 {
                Err("invalid user.export_data payload".to_string())
            } else {
                build_user_data_export_zip(state, UserId(user_id), export_id).await
            }
        }
        "ap.deliver" => {
            let actor_key = job
                .payload
                .get("actor_key")
                .and_then(|v| v.as_str())
                .unwrap_or("site");
            let inbox_url = job
                .payload
                .get("inbox_url")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let activity = job
                .payload
                .get("activity")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            if inbox_url.is_empty() {
                Err("invalid ap.deliver payload".to_string())
            } else {
                deliver_ap_activity(state, actor_key, inbox_url, &activity).await
            }
        }
        "media.mirror_external_image" => {
            let url = job
                .payload
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if url.is_empty() {
                Err("invalid media.mirror_external_image payload".to_string())
            } else {
                crate::v156_handlers::mirror_single_external_image(state, url)
                    .await
                    .map(|_| ())
            }
        }
        "search.upsert_post" => {
            let post_id = job
                .payload
                .get("post_id")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            if post_id <= 0 {
                Err("invalid search.upsert_post payload".to_string())
            } else {
                sync_post_to_meilisearch(&state.pool, &state.config.search, PostId(post_id)).await
            }
        }
        "bluesky.crosspost" => {
            let topic_id = job
                .payload
                .get("topic_id")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let board_id = job
                .payload
                .get("board_id")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let title = job
                .payload
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let excerpt = job
                .payload
                .get("excerpt")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let canonical_url = job
                .payload
                .get("canonical_url")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if topic_id <= 0 || board_id <= 0 || canonical_url.is_empty() {
                Err("invalid bluesky.crosspost payload".to_string())
            } else {
                crate::plugin_ecosystem_handlers::execute_bluesky_crosspost_job(
                    state,
                    TopicId(topic_id),
                    BoardId(board_id),
                    title,
                    excerpt,
                    canonical_url,
                )
                .await
            }
        }
        other => {
            tracing::warn!(kind = %other, job_id = job.id, "unhandled background job kind");
            Ok(())
        }
    };

    match res {
        Ok(()) => {
            let _ = JobsRepo::complete(&state.pool, job.id).await;
        }
        Err(err) => {
            let idx = usize::try_from((job.attempts - 1).max(0)).unwrap_or(0);
            let delay = *WEBHOOK_RETRY_DELAYS_SECS.get(idx).unwrap_or(&3600);
            tracing::warn!(job_id = job.id, kind = %job.kind, error = %err, delay_secs = delay, "background job failed");
            let _ = JobsRepo::fail(&state.pool, job.id, &err, delay).await;
        }
    }
}
