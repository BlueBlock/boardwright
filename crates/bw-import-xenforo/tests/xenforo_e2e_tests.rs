//! Clean-room end-to-end MySQL -> Boardwright PostgreSQL integration test for `bw-import-xenforo`.

use bw_db::blob::LocalBlobStore;
use bw_import_xenforo::{AuditXenforoConfig, ImportXenforoConfig, audit_xenforo, import_xenforo};
use sqlx::{MySqlPool, PgPool};
use tempfile::TempDir;

fn raw_mysql(sql: &str) -> sqlx::query::Query<'static, sqlx::MySql, sqlx::mysql::MySqlArguments> {
    sqlx::query(sqlx::AssertSqlSafe(sql))
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn end_to_end_xenforo_audit_dry_run_and_import(pg_pool: PgPool) {
    let require_e2e = std::env::var("BW_REQUIRE_E2E").as_deref() == Ok("1");
    let Ok(mysql_url) = std::env::var("TEST_MYSQL_URL") else {
        assert!(
            !require_e2e,
            "BW_REQUIRE_E2E=1 is set but TEST_MYSQL_URL is missing"
        );
        eprintln!("Skipping xenforo_e2e_tests: TEST_MYSQL_URL not set");
        return;
    };

    let mp = MySqlPool::connect(&mysql_url).await.expect("connect mysql");
    let prefix = "xf_e2e_";
    for t in ["post", "thread", "node", "user_authenticate", "user"] {
        let _ = raw_mysql(&format!("DROP TABLE IF EXISTS `{prefix}{t}`"))
            .execute(&mp)
            .await;
    }

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}user` (
            user_id BIGINT PRIMARY KEY,
            username VARCHAR(50) NOT NULL,
            email VARCHAR(120) NOT NULL,
            is_admin INT NOT NULL DEFAULT 0,
            is_moderator INT NOT NULL DEFAULT 0,
            message_count INT NOT NULL DEFAULT 0,
            custom_title VARCHAR(50) NOT NULL DEFAULT '',
            register_date BIGINT NOT NULL DEFAULT 1700000000,
            last_activity BIGINT NOT NULL DEFAULT 1700000100
        )"
    ))
    .execute(&mp)
    .await
    .expect("create user");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}user_authenticate` (
            user_id BIGINT PRIMARY KEY,
            data BLOB NOT NULL
        )"
    ))
    .execute(&mp)
    .await
    .expect("create user_authenticate");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}node` (
            node_id BIGINT PRIMARY KEY,
            parent_node_id BIGINT NOT NULL DEFAULT 0,
            node_type_id VARCHAR(25) NOT NULL,
            title VARCHAR(100) NOT NULL,
            description TEXT,
            display_order INT NOT NULL DEFAULT 1
        )"
    ))
    .execute(&mp)
    .await
    .expect("create node");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}thread` (
            thread_id BIGINT PRIMARY KEY,
            node_id BIGINT NOT NULL,
            user_id BIGINT NOT NULL,
            username VARCHAR(50) NOT NULL,
            title VARCHAR(150) NOT NULL,
            sticky INT NOT NULL DEFAULT 0,
            discussion_open INT NOT NULL DEFAULT 1,
            discussion_state VARCHAR(20) NOT NULL DEFAULT 'visible',
            view_count BIGINT NOT NULL DEFAULT 0,
            post_date BIGINT NOT NULL DEFAULT 1700000200
        )"
    ))
    .execute(&mp)
    .await
    .expect("create thread");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}post` (
            post_id BIGINT PRIMARY KEY,
            thread_id BIGINT NOT NULL,
            user_id BIGINT NOT NULL,
            username VARCHAR(50) NOT NULL,
            message TEXT NOT NULL,
            message_state VARCHAR(20) NOT NULL DEFAULT 'visible',
            last_edit_date BIGINT NOT NULL DEFAULT 0,
            post_date BIGINT NOT NULL DEFAULT 1700000200
        )"
    ))
    .execute(&mp)
    .await
    .expect("create post");

    raw_mysql(&format!(
        "INSERT INTO `{prefix}user` VALUES
         (1, 'xf_admin', 'admin@xf.invalid', 1, 1, 1, 'Administrator', 1700000000, 1700000100),
         (2, 'xf_member', 'member@xf.invalid', 0, 0, 1, '', 1700000050, 1700000150)"
    ))
    .execute(&mp)
    .await
    .expect("seed user");

    let auth_blob =
        br#"a:1:{s:4:"hash";s:60:"$2y$10$abcdefghijklmnopqrstuv1234567890123456789012345678901";}"#
            .to_vec();
    raw_mysql(&format!(
        "INSERT INTO `{prefix}user_authenticate` VALUES (1, ?)"
    ))
    .bind(&auth_blob)
    .execute(&mp)
    .await
    .expect("seed auth");

    raw_mysql(&format!(
        "INSERT INTO `{prefix}node` VALUES
         (1, 0, 'Category', 'XenForo Cat', '', 1),
         (2, 1, 'Forum', 'XenForo Lounge', 'Synthetic XF node', 1)"
    ))
    .execute(&mp)
    .await
    .expect("seed node");

    raw_mysql(&format!(
        "INSERT INTO `{prefix}thread` VALUES
         (10, 2, 1, 'xf_admin', 'XenForo Topic', 1, 1, 'visible', 25, 1700000200)"
    ))
    .execute(&mp)
    .await
    .expect("seed thread");

    raw_mysql(&format!(
        "INSERT INTO `{prefix}post` VALUES
         (100, 10, 1, 'xf_admin', 'First XF post', 'visible', 0, 1700000200),
         (101, 10, 2, 'xf_member', '[QUOTE=\"xf_admin, post: 100, member: 1\"]First XF post[/QUOTE] Ping [USER=1]@xf_admin[/USER]', 'visible', 0, 1700000300)"
    ))
    .execute(&mp)
    .await
    .expect("seed post");

    let report = audit_xenforo(&AuditXenforoConfig {
        mysql_url: mysql_url.clone(),
        prefix: prefix.to_string(),
    })
    .await
    .expect("audit xenforo");
    assert_eq!(report.users, 2);
    assert_eq!(report.categories, 1);
    assert_eq!(report.forums, 1);
    assert_eq!(report.threads, 1);
    assert_eq!(report.posts, 2);
    assert_eq!(report.bcrypt_or_argon_passwords, 1);

    let tmp_data = TempDir::new().expect("data dir");
    let blob_store = LocalBlobStore::new(tmp_data.path());
    let summary = import_xenforo(
        &ImportXenforoConfig {
            mysql_url: mysql_url.clone(),
            prefix: prefix.to_string(),
            dry_run: false,
        },
        &pg_pool,
        &blob_store,
    )
    .await
    .expect("import xenforo");
    assert_eq!(summary.users, 2);
    assert_eq!(summary.posts, 2);

    let post_101: String = sqlx::query_scalar("SELECT body_raw FROM posts WHERE id = 101")
        .fetch_one(&pg_pool)
        .await
        .expect("post 101");
    assert_eq!(
        post_101,
        "[quote=xf_admin]First XF post[/quote] Ping @xf_admin"
    );

    for t in ["post", "thread", "node", "user_authenticate", "user"] {
        let _ = raw_mysql(&format!("DROP TABLE IF EXISTS `{prefix}{t}`"))
            .execute(&mp)
            .await;
    }
}
