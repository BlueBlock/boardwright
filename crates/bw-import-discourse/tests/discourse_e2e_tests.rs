//! Clean-room end-to-end PostgreSQL -> Boardwright PostgreSQL integration test for `bw-import-discourse`.

use bw_db::blob::LocalBlobStore;
use bw_import_discourse::{
    AuditDiscourseConfig, ImportDiscourseConfig, audit_discourse, import_discourse,
};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tempfile::TempDir;

fn replace_db_name(base_url: &str, new_db: &str) -> String {
    let (head, query) = match base_url.split_once('?') {
        Some((h, q)) => (h, Some(q)),
        None => (base_url, None),
    };
    let slash_idx = head.rfind('/').expect("DATABASE_URL must contain /dbname");
    match query {
        Some(q) => format!("{}/{new_db}?{q}", &head[..slash_idx]),
        None => format!("{}/{new_db}", &head[..slash_idx]),
    }
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn end_to_end_discourse_audit_dry_run_and_import(target_pg: PgPool) {
    let base_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let src_db_name = format!("bw_discourse_src_e2e_{}", std::process::id());

    // Create an isolated source Postgres database on the same server
    let admin_pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&base_url)
        .await
        .expect("connect admin pg");
    let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS \"{src_db_name}\" WITH (FORCE)"
    )))
    .execute(&admin_pool)
    .await;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE DATABASE \"{src_db_name}\""
    )))
    .execute(&admin_pool)
    .await
    .expect("create discourse source db");

    let src_url = replace_db_name(&base_url, &src_db_name);
    let src_pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&src_url)
        .await
        .expect("connect discourse src");

    sqlx::query(
        "CREATE TABLE users (
            id INT PRIMARY KEY,
            username TEXT NOT NULL,
            name TEXT,
            admin BOOLEAN NOT NULL DEFAULT FALSE,
            moderator BOOLEAN NOT NULL DEFAULT FALSE,
            title TEXT,
            active BOOLEAN NOT NULL DEFAULT TRUE,
            last_seen_at TIMESTAMPTZ,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(&src_pool)
    .await
    .expect("create users");

    sqlx::query(
        "CREATE TABLE user_emails (
            user_id INT NOT NULL,
            email TEXT NOT NULL,
            \"primary\" BOOLEAN NOT NULL DEFAULT TRUE
        )",
    )
    .execute(&src_pool)
    .await
    .expect("create user_emails");

    sqlx::query(
        "CREATE TABLE categories (
            id INT PRIMARY KEY,
            parent_category_id INT,
            name TEXT NOT NULL,
            slug TEXT NOT NULL,
            description TEXT,
            position INT DEFAULT 0
        )",
    )
    .execute(&src_pool)
    .await
    .expect("create categories");

    sqlx::query(
        "CREATE TABLE topics (
            id INT PRIMARY KEY,
            category_id INT,
            user_id INT,
            title TEXT NOT NULL,
            slug TEXT NOT NULL,
            archetype TEXT NOT NULL DEFAULT 'regular',
            pinned_at TIMESTAMPTZ,
            closed BOOLEAN NOT NULL DEFAULT FALSE,
            visible BOOLEAN NOT NULL DEFAULT TRUE,
            views INT DEFAULT 0,
            deleted_at TIMESTAMPTZ,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(&src_pool)
    .await
    .expect("create topics");

    sqlx::query(
        "CREATE TABLE posts (
            id INT PRIMARY KEY,
            topic_id INT NOT NULL,
            user_id INT,
            raw TEXT NOT NULL,
            post_type INT NOT NULL DEFAULT 1,
            hidden BOOLEAN NOT NULL DEFAULT FALSE,
            edit_reason TEXT,
            deleted_at TIMESTAMPTZ,
            updated_at TIMESTAMPTZ,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )",
    )
    .execute(&src_pool)
    .await
    .expect("create posts");

    sqlx::query("CREATE TABLE uploads (id INT PRIMARY KEY)")
        .execute(&src_pool)
        .await
        .expect("create uploads");

    // Seed synthetic Discourse rows (-1 system user excluded by importer)
    sqlx::query(
        "INSERT INTO users (id, username, name, admin, moderator, title, active) VALUES
         (-1, 'system', 'System', TRUE, TRUE, '', TRUE),
         (1, 'disc_admin', 'Disc Admin', TRUE, FALSE, 'Staff', TRUE),
         (2, 'disc_member', 'Disc Member', FALSE, FALSE, '', TRUE)",
    )
    .execute(&src_pool)
    .await
    .expect("seed users");

    sqlx::query(
        "INSERT INTO user_emails (user_id, email, \"primary\") VALUES
         (1, 'admin@discourse.invalid', TRUE),
         (2, 'member@discourse.invalid', TRUE)",
    )
    .execute(&src_pool)
    .await
    .expect("seed emails");

    sqlx::query(
        "INSERT INTO categories (id, parent_category_id, name, slug, description, position) VALUES
         (10, NULL, 'Engineering', 'engineering', 'Systems chat', 1),
         (11, 10, 'Rust Subboard', 'rust-subboard', 'Nested category', 2)",
    )
    .execute(&src_pool)
    .await
    .expect("seed categories");

    sqlx::query(
        "INSERT INTO topics (id, category_id, user_id, title, slug, archetype, views) VALUES
         (50, 11, 1, 'Discourse Migration Topic', 'discourse-migration-topic', 'regular', 88)",
    )
    .execute(&src_pool)
    .await
    .expect("seed topics");

    sqlx::query(
        "INSERT INTO posts (id, topic_id, user_id, raw, post_type) VALUES
         (500, 50, 1, 'Hello **Markdown** from Discourse!', 1),
         (501, 50, 2, '[quote=\"disc_admin, post:1, topic:50\"]\nHello **Markdown**\n[/quote]\nWelcome aboard!', 1)",
    )
    .execute(&src_pool)
    .await
    .expect("seed posts");

    let report = audit_discourse(&AuditDiscourseConfig {
        source_pg_url: src_url.clone(),
    })
    .await
    .expect("audit discourse");
    assert_eq!(report.users, 2);
    assert_eq!(report.categories, 2);
    assert_eq!(report.topics, 1);
    assert_eq!(report.posts, 2);

    let tmp_data = TempDir::new().expect("data dir");
    let blob_store = LocalBlobStore::new(tmp_data.path());
    let summary = import_discourse(
        &ImportDiscourseConfig {
            source_pg_url: src_url,
            dry_run: false,
        },
        &target_pg,
        &blob_store,
    )
    .await
    .expect("import discourse");
    assert_eq!(summary.users, 2);
    assert_eq!(summary.boards, 2);
    assert_eq!(summary.topics, 1);
    assert_eq!(summary.posts, 2);

    let (body501, fmt501): (String, String) =
        sqlx::query_as("SELECT body_raw, body_format FROM posts WHERE id = 501")
            .fetch_one(&target_pg)
            .await
            .expect("post 501");
    assert_eq!(fmt501, "markdown");
    assert!(body501.contains("> **disc_admin wrote:**"));
    assert!(body501.contains("Welcome aboard!"));

    src_pool.close().await;
    let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS \"{src_db_name}\" WITH (FORCE)"
    )))
    .execute(&admin_pool)
    .await;
}
