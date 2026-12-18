//! Clean-room end-to-end MySQL -> Boardwright PostgreSQL integration test for `bw-import-mybb`.

use bw_db::blob::LocalBlobStore;
use bw_import_mybb::{AuditMybbConfig, ImportMybbConfig, audit_mybb, import_mybb};
use sqlx::{MySqlPool, PgPool};
use tempfile::TempDir;

fn raw_mysql(sql: &str) -> sqlx::query::Query<'static, sqlx::MySql, sqlx::mysql::MySqlArguments> {
    sqlx::query(sqlx::AssertSqlSafe(sql))
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn end_to_end_mybb_audit_dry_run_and_import(pg_pool: PgPool) {
    let require_e2e = std::env::var("BW_REQUIRE_E2E").as_deref() == Ok("1");
    let Ok(mysql_url) = std::env::var("TEST_MYSQL_URL") else {
        assert!(
            !require_e2e,
            "BW_REQUIRE_E2E=1 is set but TEST_MYSQL_URL is missing"
        );
        eprintln!("Skipping mybb_e2e_tests: TEST_MYSQL_URL not set");
        return;
    };

    let mp = MySqlPool::connect(&mysql_url).await.expect("connect mysql");
    let prefix = "mybb_e2e_";
    for t in ["attachments", "posts", "threads", "forums", "users"] {
        let _ = raw_mysql(&format!("DROP TABLE IF EXISTS `{prefix}{t}`"))
            .execute(&mp)
            .await;
    }

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}users` (
            uid BIGINT PRIMARY KEY,
            username VARCHAR(120) NOT NULL,
            email VARCHAR(220) NOT NULL,
            password VARCHAR(255) NOT NULL,
            usergroup INT NOT NULL DEFAULT 2,
            postnum INT NOT NULL DEFAULT 0,
            usertitle VARCHAR(250) NOT NULL DEFAULT '',
            signature TEXT,
            regdate BIGINT NOT NULL DEFAULT 1700000000,
            lastvisit BIGINT NOT NULL DEFAULT 1700000100
        )"
    ))
    .execute(&mp)
    .await
    .expect("create users");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}forums` (
            fid BIGINT PRIMARY KEY,
            pid BIGINT NOT NULL DEFAULT 0,
            type VARCHAR(4) NOT NULL DEFAULT 'f',
            name VARCHAR(120) NOT NULL,
            description TEXT,
            disporder INT NOT NULL DEFAULT 1
        )"
    ))
    .execute(&mp)
    .await
    .expect("create forums");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}threads` (
            tid BIGINT PRIMARY KEY,
            fid BIGINT NOT NULL,
            uid BIGINT NOT NULL,
            username VARCHAR(120) NOT NULL,
            subject VARCHAR(255) NOT NULL,
            sticky INT NOT NULL DEFAULT 0,
            closed VARCHAR(30) NOT NULL DEFAULT '',
            visible INT NOT NULL DEFAULT 1,
            views BIGINT NOT NULL DEFAULT 0,
            dateline BIGINT NOT NULL DEFAULT 1700000200
        )"
    ))
    .execute(&mp)
    .await
    .expect("create threads");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}posts` (
            pid BIGINT PRIMARY KEY,
            tid BIGINT NOT NULL,
            fid BIGINT NOT NULL,
            uid BIGINT NOT NULL,
            username VARCHAR(120) NOT NULL,
            subject VARCHAR(255) NOT NULL,
            message TEXT NOT NULL,
            visible INT NOT NULL DEFAULT 1,
            edittime BIGINT NOT NULL DEFAULT 0,
            editreason VARCHAR(150) NOT NULL DEFAULT '',
            dateline BIGINT NOT NULL DEFAULT 1700000200
        )"
    ))
    .execute(&mp)
    .await
    .expect("create posts");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}attachments` (
            aid BIGINT PRIMARY KEY,
            pid BIGINT NOT NULL,
            uid BIGINT NOT NULL,
            filename VARCHAR(255) NOT NULL,
            filetype VARCHAR(120) NOT NULL,
            attachname VARCHAR(255) NOT NULL,
            downloads INT NOT NULL DEFAULT 0,
            dateuploaded BIGINT NOT NULL DEFAULT 1700000200
        )"
    ))
    .execute(&mp)
    .await
    .expect("create attachments");

    raw_mysql(&format!(
        "INSERT INTO `{prefix}users` VALUES
         (1, 'mybb_admin', 'admin@mybb.invalid', '$2y$10$abcdefghijklmnopqrstuv1234567890123456789012345678901', 4, 1, 'Founder', '', 1700000000, 1700000100),
         (2, 'mybb_user', 'user@mybb.invalid', '0123456789abcdef0123456789abcdef', 2, 1, 'Member', '', 1700000020, 1700000120)"
    ))
    .execute(&mp)
    .await
    .expect("seed users");

    raw_mysql(&format!(
        "INSERT INTO `{prefix}forums` VALUES
         (1, 0, 'c', 'MyBB Category', '', 1),
         (2, 1, 'f', 'MyBB Discussion', 'Synthetic MyBB forum', 1)"
    ))
    .execute(&mp)
    .await
    .expect("seed forums");

    raw_mysql(&format!(
        "INSERT INTO `{prefix}threads` VALUES
         (10, 2, 1, 'mybb_admin', 'Hello MyBB', 0, '', 1, 15, 1700000200)"
    ))
    .execute(&mp)
    .await
    .expect("seed threads");

    raw_mysql(&format!(
        "INSERT INTO `{prefix}posts` VALUES
         (100, 10, 2, 1, 'mybb_admin', 'Hello MyBB', 'Opening post from MyBB', 1, 0, '', 1700000200),
         (101, 10, 2, 2, 'mybb_user', 'RE: Hello MyBB', '[quote=''mybb_admin'' pid=''100'' dateline=''1700000200'']Opening post[/quote] Agreed!', 1, 0, '', 1700000300)"
    ))
    .execute(&mp)
    .await
    .expect("seed posts");

    let tmp_up = TempDir::new().expect("uploads dir");
    let tmp_data = TempDir::new().expect("data dir");
    std::fs::write(
        tmp_up.path().join("post_1_att.attach"),
        b"mybb-file-content",
    )
    .expect("write att");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}attachments` VALUES
         (7, 100, 1, 'readme.txt', 'text/plain', 'post_1_att.attach', 2, 1700000200)"
    ))
    .execute(&mp)
    .await
    .expect("seed attachment");

    let report = audit_mybb(&AuditMybbConfig {
        mysql_url: mysql_url.clone(),
        prefix: prefix.to_string(),
        uploads_dir: Some(tmp_up.path().to_path_buf()),
    })
    .await
    .expect("audit mybb");
    assert_eq!(report.users, 2);
    assert_eq!(report.posts, 2);
    assert_eq!(report.attachments_total, 1);
    assert_eq!(report.attachments_missing_on_disk, 0);
    assert_eq!(report.passwords.bcrypt, 1);
    assert_eq!(report.passwords.legacy_md5_needs_reset, 1);

    let blob_store = LocalBlobStore::new(tmp_data.path());
    let summary = import_mybb(
        &ImportMybbConfig {
            mysql_url: mysql_url.clone(),
            prefix: prefix.to_string(),
            uploads_dir: Some(tmp_up.path().to_path_buf()),
            dry_run: false,
        },
        &pg_pool,
        &blob_store,
    )
    .await
    .expect("import mybb");
    assert_eq!(summary.users, 2);
    assert_eq!(summary.posts, 2);
    assert_eq!(summary.attachments_present, 1);

    let quote_post: String = sqlx::query_scalar("SELECT body_raw FROM posts WHERE id = 101")
        .fetch_one(&pg_pool)
        .await
        .expect("post 101");
    assert_eq!(quote_post, "[quote=mybb_admin]Opening post[/quote] Agreed!");

    for t in ["attachments", "posts", "threads", "forums", "users"] {
        let _ = raw_mysql(&format!("DROP TABLE IF EXISTS `{prefix}{t}`"))
            .execute(&mp)
            .await;
    }
}
