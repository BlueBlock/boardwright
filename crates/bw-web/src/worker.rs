//! Background PostgreSQL `jobs` worker loop (`FOR UPDATE SKIP LOCKED`), stale-lock reaper,
//! email/webhook execution, and scheduled maintenance rollups.

use std::sync::atomic::Ordering;
use std::time::Duration;

use bw_core::types::{PostId, UserId};
use bw_db::jobs::{JobRecord, JobsRepo};
use bw_db::settings::SettingsRepo;
use bw_db::v14::AutoLockRepo;
use bw_plugins::activity::ActivityRepo;

use crate::ecosystem_handlers::deliver_ap_activity;
use crate::mailer::SmtpMailer;
use crate::search_backend::sync_post_to_meilisearch;
use crate::state::AppState;
use crate::wave2_handlers::build_user_data_export_zip;
use crate::webhooks::{WEBHOOK_RETRY_DELAYS_SECS, dispatch_webhook_delivery};

pub async fn run_job_worker_loop(state: AppState) {
    let worker_id = format!("bw-worker-{}", std::process::id());
    let mailer = SmtpMailer::new(state.config.smtp.clone());
    let mut tick_count: u64 = 0;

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

        tick_count = tick_count.wrapping_add(1);
        // Every ~60s reap stale locks & enforce scheduled topic auto-locks.
        if tick_count.is_multiple_of(30) {
            let _ = JobsRepo::reap_stale_locks(&state.pool, 300).await;
            let _ = AutoLockRepo::lock_due_topics(&state.pool).await;
        }
        // Every ~5 minutes capture an online presence sample & prune stale presence rows.
        if tick_count.is_multiple_of(150) {
            let track_guests = SettingsRepo::load_all(&state.pool)
                .await
                .is_ok_and(|s| s.activity_track_guests);
            let _ = ActivityRepo::record_sample(&state.pool, track_guests).await;
        }
        // Every ~1h refresh daily rollups, current month's live monthly row, heatmap, and prune expired auth.
        if tick_count.is_multiple_of(1800) {
            let _ = ActivityRepo::rollup_daily(&state.pool, 2).await;
            let _ = ActivityRepo::refresh_current_month(&state.pool).await;
            let _ = ActivityRepo::rebuild_heatmap(&state.pool).await;
            let _ = JobsRepo::prune_expired_auth_state(&state.pool).await;
            if let Ok(keys) = JobsRepo::prune_abandoned_attachments(&state.pool, 24).await {
                for (sk, tk) in keys {
                    let _ = state.blob_store.delete(&sk).await;
                    if let Some(thumb) = tk {
                        let _ = state.blob_store.delete(&thumb).await;
                    }
                }
            }
        }

        tokio::time::sleep(Duration::from_secs(2)).await;
    }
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
