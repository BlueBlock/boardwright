//! Live external-service integration smoke tests for SMTP (Mailpit),
//! S3-compatible object storage (MinIO), and Meilisearch search indexing/querying.
//!
//! These tests skip locally unless their `TEST_*` environment variables are set,
//! and fail loudly when `BW_REQUIRE_EXTERNAL_SERVICES=1` (enabled in CI).

use std::time::Duration;

use bw_core::blob::BlobStore as _;
use bw_core::password::{Argon2Config, hash_password};
use bw_core::search::parse_search_query;
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, CategoryId, PasswordScheme, REGISTERED_GROUP_ID,
};
use bw_db::forum::{CreateTopicInput, ForumRepo};
use bw_db::s3_blob::{S3BlobStore, S3Config};
use bw_db::users::{NewUserInput, UserRepo};
use bw_web::config::{SearchConfig, SmtpConfig};
use bw_web::mailer::SmtpMailer;
use bw_web::search_backend::{execute_structured_search, reindex_all_to_meilisearch};
use bytes::Bytes;
use chrono::Utc;
use hmac::{Hmac, Mac};
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use zeroize::Zeroizing;

fn require_external() -> bool {
    std::env::var("BW_REQUIRE_EXTERNAL_SERVICES").as_deref() == Ok("1")
}

async fn ensure_s3_bucket(
    endpoint: &str,
    bucket: &str,
    region: &str,
    access_key: &str,
    secret_key: &str,
) {
    type HmacSha256 = Hmac<Sha256>;
    let now = Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let base = endpoint.trim_end_matches('/');
    let url = reqwest::Url::parse(&format!("{base}/{bucket}")).expect("parse bucket url");
    let host = match url.port() {
        Some(p) => format!("{}:{p}", url.host_str().expect("host")),
        None => url.host_str().expect("host").to_string(),
    };
    let empty_hash = hex::encode(Sha256::digest([]));
    let canonical = format!(
        "PUT\n{}\n\nhost:{host}\nx-amz-content-sha256:{empty_hash}\nx-amz-date:{amz_date}\n\nhost;x-amz-content-sha256;x-amz-date\n{empty_hash}",
        url.path()
    );
    let scope = format!("{date_stamp}/{region}/s3/aws4_request");
    let sts = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex::encode(Sha256::digest(canonical.as_bytes()))
    );
    let hmac = |k: &[u8], m: &[u8]| -> Vec<u8> {
        let mut mac = HmacSha256::new_from_slice(k).expect("hmac key");
        mac.update(m);
        mac.finalize().into_bytes().to_vec()
    };
    let k_date = hmac(
        format!("AWS4{secret_key}").as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac(&k_date, region.as_bytes());
    let k_service = hmac(&k_region, b"s3");
    let k_signing = hmac(&k_service, b"aws4_request");
    let sig = hex::encode(hmac(&k_signing, sts.as_bytes()));
    let auth = format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{scope}, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature={sig}"
    );

    let resp = reqwest::Client::new()
        .put(url)
        .header("x-amz-date", amz_date)
        .header("x-amz-content-sha256", empty_hash)
        .header("authorization", auth)
        .send()
        .await
        .expect("create bucket request");
    let st = resp.status();
    assert!(
        st.is_success() || st.as_u16() == 409,
        "unexpected S3 CreateBucket status: {st}"
    );
}

#[tokio::test]
async fn live_smtp_delivery_verified_via_mailpit_api() {
    let Ok(host) = std::env::var("TEST_SMTP_HOST") else {
        assert!(
            !require_external(),
            "BW_REQUIRE_EXTERNAL_SERVICES=1 is set but TEST_SMTP_HOST is missing"
        );
        eprintln!("Skipping live_smtp_delivery_verified_via_mailpit_api: TEST_SMTP_HOST not set");
        return;
    };
    let port: u16 = std::env::var("TEST_SMTP_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1025);
    let api_url = std::env::var("TEST_MAILPIT_API_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:8025".to_string());

    let mailer = SmtpMailer::new(SmtpConfig {
        enabled: true,
        host,
        port,
        username: String::new(),
        password: String::new(),
        from_address: "noreply@boardwright.invalid".to_string(),
        from_name: "Boardwright CI".to_string(),
        allow_insecure_plaintext: true,
    });

    let unique_subj = format!(
        "Boardwright Smoke Email {}",
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    );
    mailer
        .send_plain_email(
            "recipient@boardwright.invalid",
            &unique_subj,
            "Hello from Boardwright live SMTP test.",
        )
        .await
        .expect("send_plain_email");

    let client = reqwest::Client::new();
    let mut found = false;
    for _ in 0..10 {
        let resp = client
            .get(format!("{}/api/v1/messages", api_url.trim_end_matches('/')))
            .send()
            .await
            .expect("query mailpit");
        assert!(resp.status().is_success());
        let body = resp.text().await.expect("mailpit body");
        if body.contains(&unique_subj) {
            found = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        found,
        "sent email subject '{unique_subj}' not found in Mailpit"
    );
}

#[tokio::test]
async fn live_s3_blob_store_put_get_presign_and_delete_against_minio() {
    let Ok(endpoint) = std::env::var("TEST_S3_ENDPOINT") else {
        assert!(
            !require_external(),
            "BW_REQUIRE_EXTERNAL_SERVICES=1 is set but TEST_S3_ENDPOINT is missing"
        );
        eprintln!(
            "Skipping live_s3_blob_store_put_get_presign_and_delete_against_minio: TEST_S3_ENDPOINT not set"
        );
        return;
    };
    let bucket = std::env::var("TEST_S3_BUCKET").unwrap_or_else(|_| "bw-test-bucket".to_string());
    let region = std::env::var("TEST_S3_REGION").unwrap_or_else(|_| "us-east-1".to_string());
    let access_key =
        std::env::var("TEST_S3_ACCESS_KEY").unwrap_or_else(|_| "minioadmin".to_string());
    let secret_key =
        std::env::var("TEST_S3_SECRET_KEY").unwrap_or_else(|_| "minioadmin".to_string());

    ensure_s3_bucket(&endpoint, &bucket, &region, &access_key, &secret_key).await;

    let store = S3BlobStore::new(S3Config {
        bucket,
        region,
        endpoint,
        access_key_id: access_key,
        secret_access_key: secret_key,
        presign_ttl_seconds: 120,
    })
    .expect("build S3BlobStore");

    let key = "att/ab/cd/live_smoke_blob.bin";
    let payload = Bytes::from_static(b"boardwright-s3-live-payload-verified");
    store.put(key, payload.clone()).await.expect("S3 put");

    let fetched = store.get(key).await.expect("S3 get").expect("blob present");
    assert_eq!(fetched, payload);

    let presigned = store
        .presign_get(
            key,
            Duration::from_secs(60),
            Some("inline; filename=\"smoke.bin\""),
        )
        .await
        .expect("presign")
        .expect("some presigned url");
    let http_resp = reqwest::get(&presigned).await.expect("GET presigned URL");
    assert!(
        http_resp.status().is_success(),
        "presigned GET failed with {}",
        http_resp.status()
    );
    let http_bytes = http_resp.bytes().await.expect("presigned bytes");
    assert_eq!(http_bytes, payload);

    store.delete(key).await.expect("S3 delete");
    assert!(store.get(key).await.expect("S3 get after delete").is_none());
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn live_meilisearch_reindex_and_rbac_filtered_query(pool: PgPool) {
    let Ok(meili_url) = std::env::var("TEST_MEILI_URL") else {
        assert!(
            !require_external(),
            "BW_REQUIRE_EXTERNAL_SERVICES=1 is set but TEST_MEILI_URL is missing"
        );
        eprintln!(
            "Skipping live_meilisearch_reindex_and_rbac_filtered_query: TEST_MEILI_URL not set"
        );
        return;
    };
    let api_key = std::env::var("TEST_MEILI_API_KEY").unwrap_or_default();

    let pw = Zeroizing::new("meili-test-pass-123".to_string());
    let hash = hash_password(&pw, Argon2Config::default()).expect("hash");
    let user = UserRepo::create_user(
        &pool,
        NewUserInput {
            username: "meili_author".to_string(),
            display_name: "Meili Author".to_string(),
            email: "meili@example.invalid".to_string(),
            password_hash: hash,
            password_scheme: PasswordScheme::Argon2id,
            status: AccountStatus::Active,
            primary_group_id: REGISTERED_GROUP_ID,
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days: 0,
        },
    )
    .await
    .expect("user");

    let cat = ForumRepo::create_category(&pool, "Search Cat", "search-cat", 1)
        .await
        .expect("cat");
    let pub_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Public Board",
        "public-board",
        "",
        1,
        true,
    )
    .await
    .expect("pub board");
    let priv_board = ForumRepo::create_board(
        &pool,
        CategoryId(cat.id),
        None,
        1,
        "Secret Board",
        "secret-board",
        "",
        2,
        true,
    )
    .await
    .expect("priv board");

    let token = format!("quantumwidget{}", Utc::now().timestamp_millis());
    ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: user.user_id(),
            author_name_snapshot: user.display_name.clone(),
            title: format!("Public {token} Discussion"),
            slug: "public-meili-topic".to_string(),
            body_raw: format!("Public post mentioning {token} clearly."),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("pub topic");

    ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(priv_board.id),
            prefix_id: None,
            author_id: user.user_id(),
            author_name_snapshot: user.display_name.clone(),
            title: format!("Secret {token} Discussion"),
            slug: "secret-meili-topic".to_string(),
            body_raw: format!("Confidential post mentioning {token} only for staff."),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("priv topic");

    let idx_name = format!("bw_test_posts_{}", std::process::id());
    let search_cfg = SearchConfig {
        backend: "meilisearch".to_string(),
        meilisearch_url: meili_url.clone(),
        meilisearch_api_key: api_key.clone(),
        meilisearch_index: idx_name.clone(),
    };

    let indexed = reindex_all_to_meilisearch(&pool, &search_cfg)
        .await
        .expect("reindex_all_to_meilisearch");
    assert_eq!(indexed, 2);

    // Wait briefly for Meilisearch async indexing pipeline to finish
    let parsed = parse_search_query(&token);
    let mut hits = Vec::new();
    for _ in 0..20 {
        hits = execute_structured_search(
            &pool,
            &search_cfg,
            &[BoardId(pub_board.id)],
            &parsed,
            "english",
            20,
            0,
        )
        .await
        .expect("meilisearch query");
        if !hits.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    assert_eq!(
        hits.len(),
        1,
        "RBAC filter must return only the allowed public board hit"
    );
    assert_eq!(hits[0].board_id, pub_board.id);

    // Clean up temporary index
    let mut del = reqwest::Client::new().delete(format!(
        "{}/indexes/{idx_name}",
        meili_url.trim_end_matches('/')
    ));
    if !api_key.is_empty() {
        del = del.bearer_auth(&api_key);
    }
    let _ = del.send().await;
}
