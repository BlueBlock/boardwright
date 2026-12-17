//! Post-import parity verifier (`boardwright import verify`).

use bw_core::blob::BlobStore;
use serde::Serialize;
use sqlx::PgPool;

use crate::ImportError;

#[derive(Debug, Clone, Default, Serialize)]
pub struct ExpectedCounts {
    pub categories: i64,
    pub boards: i64,
    pub users: i64,
    pub topics: i64,
    pub posts: i64,
    pub attachments: i64,
    pub polls: i64,
    pub poll_choices: i64,
    pub pm_messages: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ActualCounts {
    pub categories: i64,
    pub boards: i64,
    pub users: i64,
    pub topics: i64,
    pub posts: i64,
    pub attachments: i64,
    pub polls: i64,
    pub poll_choices: i64,
    pub pm_messages: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ParityReport {
    pub passed: bool,
    pub actual: ActualCounts,
    pub expected: Option<ExpectedCounts>,
    pub unrendered_posts: i64,
    pub missing_search_tsv: i64,
    pub topic_counter_mismatches: i64,
    pub board_counter_mismatches: i64,
    pub attachments_checked: usize,
    pub attachments_missing_or_corrupt: usize,
    pub sequence_errors: Vec<String>,
    pub failures: Vec<String>,
}

/// Identity tables that must satisfy `last_value >= MAX(id)`.
pub const IDENTITY_TABLES: &[&str] = &[
    "groups",
    "users",
    "categories",
    "permission_profiles",
    "boards",
    "polls",
    "poll_choices",
    "topics",
    "posts",
    "attachments",
    "smileys",
    "bans",
    "pm_conversations",
    "pm_messages",
    "pm_labels",
    "user_drafts",
    "reports",
    "report_comments",
    "warnings",
    "audit_log",
    "custom_profile_fields",
];

pub async fn verify_import(
    pool: &PgPool,
    blob_store: &dyn BlobStore,
    expected: Option<&ExpectedCounts>,
    blob_sample_limit: usize,
) -> Result<ParityReport, ImportError> {
    let mut failures = Vec::new();

    // 1. Counts
    let categories: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM categories")
        .fetch_one(pool)
        .await?;
    let boards: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM boards")
        .fetch_one(pool)
        .await?;
    let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(pool)
        .await?;
    let topics: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM topics WHERE deleted_at IS NULL")
        .fetch_one(pool)
        .await?;
    let posts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM posts WHERE deleted_at IS NULL")
        .fetch_one(pool)
        .await?;
    let attachments: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM attachments")
        .fetch_one(pool)
        .await?;
    let polls: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM polls")
        .fetch_one(pool)
        .await?;
    let poll_choices: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM poll_choices")
        .fetch_one(pool)
        .await?;
    let pm_messages: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pm_messages")
        .fetch_one(pool)
        .await?;

    let actual = ActualCounts {
        categories,
        boards,
        users,
        topics,
        posts,
        attachments,
        polls,
        poll_choices,
        pm_messages,
    };

    if let Some(exp) = expected {
        let pairs = [
            ("categories", actual.categories, exp.categories),
            ("boards", actual.boards, exp.boards),
            ("users", actual.users, exp.users),
            ("topics", actual.topics, exp.topics),
            ("posts", actual.posts, exp.posts),
            ("attachments", actual.attachments, exp.attachments),
            ("polls", actual.polls, exp.polls),
            ("poll_choices", actual.poll_choices, exp.poll_choices),
            ("pm_messages", actual.pm_messages, exp.pm_messages),
        ];
        for (label, got, want) in pairs {
            if got < want {
                failures.push(format!(
                    "row count mismatch for {label}: got {got}, expected >= {want}"
                ));
            }
        }
    }

    // 2. Sequence integrity
    let mut sequence_errors = Vec::new();
    for table in IDENTITY_TABLES {
        let sql = format!(
            "SELECT
                COALESCE((SELECT MAX(id) FROM {table}), 0)::bigint,
                COALESCE((SELECT last_value FROM pg_sequences WHERE sequencename = (SELECT SPLIT_PART(pg_get_serial_sequence('{table}', 'id'), '.', 2))), 0)::bigint"
        );
        let (max_id, last_val): (i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .fetch_one(pool)
            .await?;
        if max_id > 0 && last_val < max_id {
            let msg = format!("{table}: sequence last_value={last_val} < MAX(id)={max_id}");
            sequence_errors.push(msg.clone());
            failures.push(msg);
        }
    }

    // 3. Topic & board counter/pointer consistency
    let topic_counter_mismatches: i64 = sqlx::query_scalar(
        "WITH truth AS (
            SELECT
                topic_id,
                GREATEST(COUNT(*) - 1, 0)::int AS real_replies,
                MIN(id) AS real_first,
                MAX(id) AS real_last
            FROM posts
            WHERE deleted_at IS NULL AND is_approved = TRUE
            GROUP BY topic_id
        )
        SELECT COUNT(*)
        FROM topics t
        JOIN truth tr ON tr.topic_id = t.id
        WHERE t.deleted_at IS NULL
          AND (
              t.reply_count <> tr.real_replies
              OR t.first_post_id IS DISTINCT FROM tr.real_first
              OR t.last_post_id IS DISTINCT FROM tr.real_last
          )",
    )
    .fetch_one(pool)
    .await?;
    if topic_counter_mismatches > 0 {
        failures.push(format!(
            "{topic_counter_mismatches} topics have mismatched reply_count or first/last pointers"
        ));
    }

    let board_counter_mismatches: i64 = sqlx::query_scalar(
        "WITH topic_truth AS (
            SELECT board_id, COUNT(*)::int AS real_topics
            FROM topics
            WHERE deleted_at IS NULL AND is_approved = TRUE
            GROUP BY board_id
        ),
        post_truth AS (
            SELECT board_id, COUNT(*)::int AS real_posts, MAX(id) AS real_last
            FROM posts
            WHERE deleted_at IS NULL AND is_approved = TRUE
            GROUP BY board_id
        )
        SELECT COUNT(*)
        FROM boards b
        LEFT JOIN topic_truth tt ON tt.board_id = b.id
        LEFT JOIN post_truth pt ON pt.board_id = b.id
        WHERE b.topic_count <> COALESCE(tt.real_topics, 0)
           OR b.post_count <> COALESCE(pt.real_posts, 0)
           OR b.last_post_id IS DISTINCT FROM pt.real_last",
    )
    .fetch_one(pool)
    .await?;
    if board_counter_mismatches > 0 {
        failures.push(format!(
            "{board_counter_mismatches} boards have mismatched topic_count, post_count, or last_post_id"
        ));
    }

    // 4. Render & FTS checks
    let unrendered_posts: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM posts WHERE render_version = 0")
            .fetch_one(pool)
            .await?;
    if unrendered_posts > 0 {
        failures.push(format!(
            "{unrendered_posts} posts still have render_version = 0"
        ));
    }

    let missing_search_tsv: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM posts WHERE search_tsv IS NULL AND TRIM(body_raw) <> ''",
    )
    .fetch_one(pool)
    .await?;
    if missing_search_tsv > 0 {
        failures.push(format!(
            "{missing_search_tsv} non-empty posts are missing search_tsv"
        ));
    }

    // 5. BlobStore integrity
    let limit = i64::try_from(blob_sample_limit.max(1)).unwrap_or(10_000);
    let att_rows: Vec<(i64, String, i64, Vec<u8>)> = sqlx::query_as(
        "SELECT id, storage_key, size_bytes, sha256 FROM attachments ORDER BY id ASC LIMIT $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;

    let mut attachments_checked = 0usize;
    let mut attachments_missing_or_corrupt = 0usize;
    for (aid, key, want_size, want_sha) in att_rows {
        attachments_checked += 1;
        match blob_store.get(&key).await? {
            Some(bytes) => {
                use sha2::Digest as _;
                let got_size = i64::try_from(bytes.len()).unwrap_or(0);
                let got_sha = sha2::Sha256::digest(&bytes).to_vec();
                if got_size != want_size || got_sha != want_sha {
                    attachments_missing_or_corrupt += 1;
                    failures.push(format!("attachment {aid} blob size/sha256 mismatch"));
                }
            }
            None => {
                attachments_missing_or_corrupt += 1;
                failures.push(format!("attachment {aid} blob missing at key '{key}'"));
            }
        }
    }

    Ok(ParityReport {
        passed: failures.is_empty(),
        actual,
        expected: expected.cloned(),
        unrendered_posts,
        missing_search_tsv,
        topic_counter_mismatches,
        board_counter_mismatches,
        attachments_checked,
        attachments_missing_or_corrupt,
        sequence_errors,
        failures,
    })
}
