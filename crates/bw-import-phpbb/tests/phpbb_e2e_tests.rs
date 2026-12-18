//! Clean-room end-to-end MySQL -> Boardwright PostgreSQL integration test for `bw-import-phpbb`.

use bw_db::blob::LocalBlobStore;
use bw_import_phpbb::{AuditPhpbbConfig, ImportPhpbbConfig, audit_phpbb, import_phpbb};
use sqlx::{MySqlPool, PgPool};
use tempfile::TempDir;

fn raw_mysql(sql: &str) -> sqlx::query::Query<'static, sqlx::MySql, sqlx::mysql::MySqlArguments> {
    sqlx::query(sqlx::AssertSqlSafe(sql))
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn end_to_end_phpbb_audit_dry_run_and_import(pg_pool: PgPool) {
    let require_e2e = std::env::var("BW_REQUIRE_E2E").as_deref() == Ok("1");
    let Ok(mysql_url) = std::env::var("TEST_MYSQL_URL") else {
        assert!(
            !require_e2e,
            "BW_REQUIRE_E2E=1 is set but TEST_MYSQL_URL is missing"
        );
        eprintln!("Skipping phpbb_e2e_tests: TEST_MYSQL_URL not set");
        return;
    };

    let mp = MySqlPool::connect(&mysql_url).await.expect("connect mysql");
    let prefix = "phpbb_e2e_";
    for t in ["attachments", "posts", "topics", "forums", "users"] {
        let _ = raw_mysql(&format!("DROP TABLE IF EXISTS `{prefix}{t}`"))
            .execute(&mp)
            .await;
    }

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}users` (
            user_id BIGINT PRIMARY KEY,
            username VARCHAR(255) NOT NULL,
            user_email VARCHAR(255) NOT NULL,
            user_password VARCHAR(255) NOT NULL,
            user_type INT NOT NULL DEFAULT 0,
            user_posts INT NOT NULL DEFAULT 0,
            user_sig TEXT,
            user_sig_bbcode_uid VARCHAR(16) DEFAULT '',
            user_regdate BIGINT NOT NULL DEFAULT 1700000000,
            user_lastvisit BIGINT NOT NULL DEFAULT 1700000100
        )"
    ))
    .execute(&mp)
    .await
    .expect("create users");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}forums` (
            forum_id BIGINT PRIMARY KEY,
            parent_id BIGINT NOT NULL DEFAULT 0,
            forum_type INT NOT NULL DEFAULT 1,
            forum_name VARCHAR(255) NOT NULL,
            forum_desc TEXT,
            left_id INT NOT NULL DEFAULT 1
        )"
    ))
    .execute(&mp)
    .await
    .expect("create forums");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}topics` (
            topic_id BIGINT PRIMARY KEY,
            forum_id BIGINT NOT NULL,
            topic_poster BIGINT NOT NULL,
            topic_first_poster_name VARCHAR(255) NOT NULL,
            topic_title VARCHAR(255) NOT NULL,
            topic_type INT NOT NULL DEFAULT 0,
            topic_status INT NOT NULL DEFAULT 0,
            topic_visibility INT NOT NULL DEFAULT 1,
            topic_views BIGINT NOT NULL DEFAULT 0,
            topic_time BIGINT NOT NULL DEFAULT 1700000200
        )"
    ))
    .execute(&mp)
    .await
    .expect("create topics");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}posts` (
            post_id BIGINT PRIMARY KEY,
            topic_id BIGINT NOT NULL,
            forum_id BIGINT NOT NULL,
            poster_id BIGINT NOT NULL,
            post_username VARCHAR(255) NOT NULL DEFAULT '',
            post_subject VARCHAR(255) NOT NULL DEFAULT '',
            post_text TEXT NOT NULL,
            bbcode_uid VARCHAR(16) NOT NULL DEFAULT '',
            post_visibility INT NOT NULL DEFAULT 1,
            post_edit_time BIGINT NOT NULL DEFAULT 0,
            post_edit_reason VARCHAR(255) NOT NULL DEFAULT '',
            poster_ip VARCHAR(64) NOT NULL DEFAULT '198.51.100.10',
            post_time BIGINT NOT NULL DEFAULT 1700000200
        )"
    ))
    .execute(&mp)
    .await
    .expect("create posts");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}attachments` (
            attach_id BIGINT PRIMARY KEY,
            post_msg_id BIGINT NOT NULL,
            poster_id BIGINT NOT NULL,
            physical_filename VARCHAR(255) NOT NULL,
            real_filename VARCHAR(255) NOT NULL,
            mimetype VARCHAR(128) NOT NULL,
            download_count INT NOT NULL DEFAULT 0,
            filetime BIGINT NOT NULL DEFAULT 1700000200,
            in_message INT NOT NULL DEFAULT 0
        )"
    ))
    .execute(&mp)
    .await
    .expect("create attachments");

    // Seed synthetic phpBB 3.x records (Anonymous user_id=1 excluded, founder user_id=2, member user_id=3)
    raw_mysql(&format!(
        "INSERT INTO `{prefix}users` VALUES
         (1, 'Anonymous', '', '', 2, 0, '', '', 1700000000, 0),
         (2, 'phpbb_admin', 'admin@phpbb.invalid', '$2y$10$abcdefghijklmnopqrstuv1234567890123456789012345678901', 3, 2, '[b:aa11bb22]Sig[/b:aa11bb22]', 'aa11bb22', 1700000000, 1700000500),
         (3, 'phpbb_member', 'member@phpbb.invalid', '$H$9legacyhashvalue1234567890abcdef', 0, 1, '', '', 1700000050, 1700000600)"
    ))
    .execute(&mp)
    .await
    .expect("seed users");

    raw_mysql(&format!(
        "INSERT INTO `{prefix}forums` VALUES
         (1, 0, 0, 'Main Category', '', 1),
         (2, 1, 1, 'General Talk', 'Synthetic phpBB board', 2)"
    ))
    .execute(&mp)
    .await
    .expect("seed forums");

    raw_mysql(&format!(
        "INSERT INTO `{prefix}topics` VALUES
         (10, 2, 2, 'phpbb_admin', 'Welcome from phpBB', 1, 0, 1, 42, 1700000200)"
    ))
    .execute(&mp)
    .await
    .expect("seed topics");

    raw_mysql(&format!(
        "INSERT INTO `{prefix}posts` VALUES
         (100, 10, 2, 2, '', 'Welcome from phpBB', '<r><B><s>[b]</s>Bold s9e<e>[/b]</e></B> text</r>', '', 1, 0, '', '198.51.100.10', 1700000200),
         (101, 10, 2, 3, '', 'Re: Welcome from phpBB', '[b:aa11bb22]Legacy UID[/b:aa11bb22] reply', 'aa11bb22', 1, 0, '', '198.51.100.11', 1700000300)"
    ))
    .execute(&mp)
    .await
    .expect("seed posts");

    let tmp_files = TempDir::new().expect("files dir");
    let tmp_data = TempDir::new().expect("data dir");
    std::fs::write(
        tmp_files.path().join("phys_file_1"),
        b"synthetic-attachment-bytes",
    )
    .expect("write attachment");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}attachments` VALUES
         (50, 100, 2, 'phys_file_1', 'notes.txt', 'text/plain', 3, 1700000200, 0)"
    ))
    .execute(&mp)
    .await
    .expect("seed attachment");

    let report = audit_phpbb(&AuditPhpbbConfig {
        mysql_url: mysql_url.clone(),
        prefix: prefix.to_string(),
        files_dir: Some(tmp_files.path().to_path_buf()),
    })
    .await
    .expect("audit phpbb");
    assert_eq!(report.users, 2);
    assert_eq!(report.categories, 1);
    assert_eq!(report.boards, 1);
    assert_eq!(report.topics, 1);
    assert_eq!(report.posts, 2);
    assert_eq!(report.attachments_total, 1);
    assert_eq!(report.attachments_missing_on_disk, 0);
    assert_eq!(report.passwords.bcrypt, 1);
    assert_eq!(report.passwords.legacy_phpass_needs_reset, 1);

    let blob_store = LocalBlobStore::new(tmp_data.path());

    let dry = import_phpbb(
        &ImportPhpbbConfig {
            mysql_url: mysql_url.clone(),
            prefix: prefix.to_string(),
            files_dir: Some(tmp_files.path().to_path_buf()),
            dry_run: true,
        },
        &pg_pool,
        &blob_store,
    )
    .await
    .expect("dry run phpbb");
    assert!(dry.dry_run);
    assert_eq!(dry.posts, 2);

    let live = import_phpbb(
        &ImportPhpbbConfig {
            mysql_url: mysql_url.clone(),
            prefix: prefix.to_string(),
            files_dir: Some(tmp_files.path().to_path_buf()),
            dry_run: false,
        },
        &pg_pool,
        &blob_store,
    )
    .await
    .expect("live import phpbb");
    assert!(!live.dry_run);
    assert_eq!(live.users, 2);
    assert_eq!(live.posts, 2);
    assert_eq!(live.attachments_present, 1);

    let body100: String = sqlx::query_scalar("SELECT body_raw FROM posts WHERE id = 100")
        .fetch_one(&pg_pool)
        .await
        .expect("post 100");
    assert!(body100.contains("[b]Bold s9e[/b]"));

    let body101: String = sqlx::query_scalar("SELECT body_raw FROM posts WHERE id = 101")
        .fetch_one(&pg_pool)
        .await
        .expect("post 101");
    assert_eq!(body101, "[b]Legacy UID[/b] reply");

    for t in ["attachments", "posts", "topics", "forums", "users"] {
        let _ = raw_mysql(&format!("DROP TABLE IF EXISTS `{prefix}{t}`"))
            .execute(&mp)
            .await;
    }
}
