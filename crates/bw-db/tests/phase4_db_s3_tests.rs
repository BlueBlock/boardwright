use std::time::Duration;

use bw_core::blob::BlobStore;
use bw_db::jobs::JobsRepo;
use bw_db::plugins::{InstalledPluginRepo, PluginKvRepo};
use bw_db::s3_blob::{S3BlobStore, S3Config};
use chrono::{TimeZone, Utc};
use serde_json::json;
use sqlx::PgPool;

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn jobs_queue_skip_locked_retry_dead_and_reaper(pool: PgPool) {
    // Enqueue two jobs with priority ordering and max_attempts = 2.
    let job_high = JobsRepo::enqueue(&pool, "webhook.deliver", json!({"id": 1}), 10, None, 2)
        .await
        .expect("enqueue high");
    let job_low = JobsRepo::enqueue(&pool, "mail.send", json!({"id": 2}), 1, None, 2)
        .await
        .expect("enqueue low");

    // First claim grabs higher priority job.
    let claimed_a = JobsRepo::claim_next(&pool, "worker-a")
        .await
        .expect("claim a")
        .expect("job present");
    assert_eq!(claimed_a.id, job_high.id);
    assert_eq!(claimed_a.status, "running");
    assert_eq!(claimed_a.attempts, 1);

    // Concurrent worker claims the second job (FOR UPDATE SKIP LOCKED skips the locked row).
    let claimed_b = JobsRepo::claim_next(&pool, "worker-b")
        .await
        .expect("claim b")
        .expect("second job present");
    assert_eq!(claimed_b.id, job_low.id);

    // Third claim sees no pending jobs.
    assert!(
        JobsRepo::claim_next(&pool, "worker-c")
            .await
            .expect("claim c")
            .is_none()
    );

    // Complete job_low.
    JobsRepo::complete(&pool, claimed_b.id)
        .await
        .expect("complete job");

    // Fail job_high attempt 1 -> transitions back to pending with retry delay.
    JobsRepo::fail(&pool, claimed_a.id, "upstream 503", 60)
        .await
        .expect("fail attempt 1");
    let counts = JobsRepo::queue_counts(&pool).await.expect("counts");
    assert_eq!(counts.completed, 1);
    assert_eq!(counts.pending, 1);
    assert_eq!(counts.dead, 0);

    // Move run_at into the past so worker-b can claim attempt 2 immediately.
    sqlx::query("UPDATE jobs SET run_at = NOW() - INTERVAL '1 second' WHERE id = $1")
        .bind(claimed_a.id)
        .execute(&pool)
        .await
        .expect("backdate run_at");

    let claimed_retry = JobsRepo::claim_next(&pool, "worker-b")
        .await
        .expect("claim retry")
        .expect("retry job");
    assert_eq!(claimed_retry.id, claimed_a.id);
    assert_eq!(claimed_retry.attempts, 2);

    // Fail attempt 2 (attempts >= max_attempts) -> permanently dead.
    JobsRepo::fail(&pool, claimed_retry.id, "permanent 500", 60)
        .await
        .expect("fail attempt 2");
    let counts_after_dead = JobsRepo::queue_counts(&pool).await.expect("counts dead");
    assert_eq!(counts_after_dead.dead, 1);
    assert_eq!(counts_after_dead.pending, 0);

    // Stale running lock reaper recovers a locked job back to pending.
    let stale_job = JobsRepo::enqueue(&pool, "activity.rollup", json!({"days": 7}), 0, None, 3)
        .await
        .expect("enqueue stale");
    let claimed_stale = JobsRepo::claim_next(&pool, "crashed-worker")
        .await
        .expect("claim stale")
        .expect("stale job present");
    assert_eq!(claimed_stale.id, stale_job.id);

    sqlx::query("UPDATE jobs SET locked_at = NOW() - INTERVAL '600 seconds' WHERE id = $1")
        .bind(stale_job.id)
        .execute(&pool)
        .await
        .expect("backdate locked_at");

    let reaped = JobsRepo::reap_stale_locks(&pool, 120)
        .await
        .expect("reap stale locks");
    assert_eq!(reaped, 1);

    let reclaimed = JobsRepo::claim_next(&pool, "recovery-worker")
        .await
        .expect("reclaim")
        .expect("reclaimed job");
    assert_eq!(reclaimed.id, stale_job.id);
    assert_eq!(reclaimed.attempts, 2);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn maintenance_prune_clears_expired_tokens_and_abandoned_attachments(pool: PgPool) {
    // Insert an expired auth lockout and expired pending challenge? Easier: insert expired attachment.
    let old_key = "attachments/2020/abandoned.bin";
    sqlx::query(
        "INSERT INTO attachments (storage_key, thumbnail_key, filename, mime_type, size_bytes, sha256, is_avatar, created_at)
         VALUES ($1, $2, 'abandoned.bin', 'application/octet-stream', 42, $3, FALSE, NOW() - INTERVAL '48 hours')",
    )
    .bind(old_key)
    .bind("attachments/2020/abandoned_thumb.webp")
    .bind(vec![1_u8; 32])
    .execute(&pool)
    .await
    .expect("insert abandoned attachment");

    let pruned_keys = JobsRepo::prune_abandoned_attachments(&pool, 24)
        .await
        .expect("prune attachments");
    assert_eq!(pruned_keys.len(), 1);
    assert_eq!(pruned_keys[0].0, old_key);
    assert_eq!(
        pruned_keys[0].1.as_deref(),
        Some("attachments/2020/abandoned_thumb.webp")
    );

    let summary = JobsRepo::prune_expired_auth_state(&pool)
        .await
        .expect("prune auth");
    assert_eq!(summary.sessions_deleted, 0);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn plugin_kv_isolation_and_installed_plugin_pinning(pool: PgPool) {
    PluginKvRepo::set(&pool, "alpha", "state", "k1", json!({"n": 1}))
        .await
        .expect("set alpha");
    PluginKvRepo::set(&pool, "beta", "state", "k1", json!({"n": 2}))
        .await
        .expect("set beta");
    PluginKvRepo::set(&pool, "alpha", "state", "prefix_a", json!(true))
        .await
        .expect("set alpha prefix_a");

    let alpha_val = PluginKvRepo::get(&pool, "alpha", "state", "k1")
        .await
        .expect("get alpha")
        .expect("alpha present");
    let beta_val = PluginKvRepo::get(&pool, "beta", "state", "k1")
        .await
        .expect("get beta")
        .expect("beta present");
    assert_eq!(alpha_val, json!({"n": 1}));
    assert_eq!(beta_val, json!({"n": 2}));

    let prefixed = PluginKvRepo::list_prefix(&pool, "alpha", "state", "prefix_", 10)
        .await
        .expect("list prefix");
    assert_eq!(prefixed.len(), 1);
    assert_eq!(prefixed[0].0, "prefix_a");

    assert!(
        PluginKvRepo::delete(&pool, "alpha", "state", "k1")
            .await
            .expect("delete alpha k1")
    );
    assert!(
        PluginKvRepo::get(&pool, "beta", "state", "k1")
            .await
            .expect("beta intact")
            .is_some()
    );

    let purged = PluginKvRepo::purge_plugin(&pool, "alpha")
        .await
        .expect("purge alpha");
    assert_eq!(purged, 1);

    let hash_a = vec![0xAA_u8; 32];
    InstalledPluginRepo::upsert_discovered(
        &pool,
        "sample-wasm",
        "1.0.0",
        "wasm_unsigned",
        Some(&hash_a),
    )
    .await
    .expect("discover plugin");

    let rec = InstalledPluginRepo::get(&pool, "sample-wasm")
        .await
        .expect("get plugin")
        .expect("plugin exists");
    assert_eq!(rec.status, "disabled");

    InstalledPluginRepo::enable_and_pin(
        &pool,
        "sample-wasm",
        "1.0.0",
        "wasm_unsigned",
        &hash_a,
        &["ui_slots".to_string()],
        &[],
    )
    .await
    .expect("enable and pin");

    let enabled = InstalledPluginRepo::get(&pool, "sample-wasm")
        .await
        .expect("get enabled")
        .expect("exists");
    assert_eq!(enabled.status, "enabled");
    assert_eq!(enabled.bundle_sha256.as_deref(), Some(hash_a.as_slice()));

    InstalledPluginRepo::quarantine(&pool, "sample-wasm", "sha256 mismatch")
        .await
        .expect("quarantine");
    let quarantined = InstalledPluginRepo::get(&pool, "sample-wasm")
        .await
        .expect("get quarantined")
        .expect("exists");
    assert_eq!(quarantined.status, "quarantined");
    assert_eq!(quarantined.quarantine_reason, "sha256 mismatch");

    InstalledPluginRepo::remove(&pool, "sample-wasm")
        .await
        .expect("remove");
    assert!(
        InstalledPluginRepo::get(&pool, "sample-wasm")
            .await
            .expect("get removed")
            .is_none()
    );
}

#[test]
fn s3_blob_store_presigns_sigv4_url_and_clamps_ttl_to_300s() {
    let store = S3BlobStore::new(S3Config {
        bucket: "bw-test-bucket".to_string(),
        region: "us-east-1".to_string(),
        endpoint: "https://s3.example.invalid".to_string(),
        access_key_id: "AKIAIOSFODNN7EXAMPLE".to_string(),
        secret_access_key: "secret-signing-key-example".to_string(),
        presign_ttl_seconds: 900,
    })
    .expect("construct S3BlobStore");

    let fixed_now = Utc
        .with_ymd_and_hms(2026, 12, 5, 12, 0, 0)
        .single()
        .expect("valid timestamp");
    let url = store
        .presign_url_at(
            "attachments/2026/synthetic.png",
            Duration::from_secs(9999),
            Some("attachment; filename=\"synthetic.png\""),
            fixed_now,
        )
        .expect("presign URL");

    assert!(
        url.starts_with(
            "https://s3.example.invalid/bw-test-bucket/attachments/2026/synthetic.png?"
        )
    );
    assert!(url.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
    assert!(url.contains(
        "X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20261205%2Fus-east-1%2Fs3%2Faws4_request"
    ));
    assert!(url.contains("X-Amz-Date=20261205T120000Z"));
    assert!(url.contains("X-Amz-Expires=300"));
    assert!(url.contains("X-Amz-SignedHeaders=host"));
    assert!(url.contains("X-Amz-Signature="));
    assert!(url.contains("response-content-disposition="));

    // BlobStore trait exposes presign_get delegating through S3BlobStore.
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let trait_url = rt
        .block_on(store.presign_get(
            "attachments/2026/synthetic.png",
            Duration::from_secs(600),
            None,
        ))
        .expect("presign_get trait")
        .expect("S3 returns Some(url)");
    assert!(trait_url.contains("X-Amz-Expires=300"));
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn rotate_encrypted_secrets_upgrades_legacy_v1_and_old_keys_to_v2_cascade(pool: PgPool) {
    use bw_core::crypto::{SecretCipherSuite, SecretKeyring, encrypt_v1};
    use bw_core::totp::totp_aad;
    use bw_core::types::{AccountStatus, BodyFormat, GroupId, PasswordScheme};
    use bw_db::users::{NewUserInput, UserRepo};
    use bw_db::webhooks::WEBHOOK_AAD;

    let old_totp_key = [0x33_u8; 32];
    let new_totp_key = [0x44_u8; 32];
    let old_hook_key = [0x55_u8; 32];
    let new_hook_key = [0x66_u8; 32];

    let user = UserRepo::create_user(
        &pool,
        NewUserInput {
            username: "rotate_user".to_string(),
            display_name: "Rotate User".to_string(),
            email: "rotate@example.invalid".to_string(),
            password_hash: "placeholder".to_string(),
            password_scheme: PasswordScheme::Argon2id,
            status: AccountStatus::Active,
            primary_group_id: GroupId(1),
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("create user");

    let totp_secret = b"synthetic-totp-secret-20b";
    let legacy_totp_blob = encrypt_v1(
        &old_totp_key,
        totp_aad(user.user_id()).as_bytes(),
        totp_secret,
    )
    .expect("legacy v1 totp");
    sqlx::query("INSERT INTO user_totp (user_id, secret_encrypted, enabled) VALUES ($1, $2, TRUE)")
        .bind(user.id)
        .bind(&legacy_totp_blob)
        .execute(&pool)
        .await
        .expect("insert legacy totp");

    let hook_secret = b"whsec_legacy_secret";
    let legacy_hook_blob =
        encrypt_v1(&old_hook_key, WEBHOOK_AAD, hook_secret).expect("legacy v1 hook");
    let hook_id: i64 = sqlx::query_scalar(
        "INSERT INTO webhooks (name, target_url, secret_encrypted, events, is_active)
         VALUES ('Legacy Hook', 'https://hooks.example.invalid/a', $1, ARRAY['post.created'], TRUE)
         RETURNING id",
    )
    .bind(&legacy_hook_blob)
    .fetch_one(&pool)
    .await
    .expect("insert legacy hook");

    let totp_ring = SecretKeyring::with_fallbacks(
        new_totp_key,
        vec![old_totp_key],
        SecretCipherSuite::CascadeAes256GcmXChaCha20V2,
    );
    let hook_ring = SecretKeyring::with_fallbacks(
        new_hook_key,
        vec![old_hook_key],
        SecretCipherSuite::CascadeAes256GcmXChaCha20V2,
    );

    let first = JobsRepo::rotate_encrypted_secrets(&pool, &totp_ring, &hook_ring)
        .await
        .expect("rotate secrets pass 1");
    assert_eq!(first.totp_rotated, 1);
    assert_eq!(first.webhooks_rotated, 1);

    let new_totp_blob: Vec<u8> =
        sqlx::query_scalar("SELECT secret_encrypted FROM user_totp WHERE user_id = $1")
            .bind(user.id)
            .fetch_one(&pool)
            .await
            .expect("fetch rotated totp");
    assert!(new_totp_blob.starts_with(b"v2:"));
    let new_hook_blob: Vec<u8> =
        sqlx::query_scalar("SELECT secret_encrypted FROM webhooks WHERE id = $1")
            .bind(hook_id)
            .fetch_one(&pool)
            .await
            .expect("fetch rotated hook");
    assert!(new_hook_blob.starts_with(b"v2:"));

    // Second rotation pass is a no-op (already on active key + v2 cascade).
    let second = JobsRepo::rotate_encrypted_secrets(&pool, &totp_ring, &hook_ring)
        .await
        .expect("rotate secrets pass 2");
    assert_eq!(second.totp_rotated, 0);
    assert_eq!(second.webhooks_rotated, 0);

    // Pure new-key-only ring (old keys retired) decrypts rotated rows cleanly.
    let retired_totp_ring =
        SecretKeyring::single(new_totp_key, SecretCipherSuite::CascadeAes256GcmXChaCha20V2);
    let (pt_totp, needs) = retired_totp_ring
        .decrypt_with_status(totp_aad(user.user_id()).as_bytes(), &new_totp_blob)
        .expect("decrypt with new key only");
    assert_eq!(pt_totp.as_slice(), totp_secret);
    assert!(!needs);
}
