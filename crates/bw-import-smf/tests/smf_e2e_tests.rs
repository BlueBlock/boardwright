use std::net::{Ipv4Addr, Ipv6Addr};

use bw_core::password::{Argon2Config, verify_password};
use bw_core::totp::decrypt_totp_secret;
use bw_core::types::{BoardId, GroupId, PasswordScheme, UserId};
use bw_db::blob::LocalBlobStore;
use bw_db::pool::run_migrations;
use bw_db::rbac::RbacRepo;
use bw_import_smf::audit::{AuditSmfConfig, audit_smf};
use bw_import_smf::reader::{ImportSmfConfig, import_smf};
use bw_import_smf::schema::SmfGeneration;
use sha1::{Digest as _, Sha1};
use sqlx::MySqlPool;
use tempfile::TempDir;
use zeroize::Zeroizing;

fn raw_mysql(sql: &str) -> sqlx::query::Query<'static, sqlx::MySql, sqlx::mysql::MySqlArguments> {
    sqlx::query(sqlx::AssertSqlSafe(sql))
}

async fn reset_isolated_test_dbs(mysql_url: &str, pp: &sqlx::PgPool) -> MySqlPool {
    let mp = MySqlPool::connect(mysql_url).await.expect("connect mysql");
    // Reset this test's isolated sqlx::test Postgres database cleanly for each SMF generation pass.
    sqlx::query("DROP SCHEMA IF EXISTS public CASCADE")
        .execute(pp)
        .await
        .expect("drop pg schema");
    sqlx::query("CREATE SCHEMA public")
        .execute(pp)
        .await
        .expect("create pg schema");
    run_migrations(pp).await.expect("run pg migrations");
    mp
}

async fn drop_prefixed_tables(mp: &MySqlPool, prefix: &str) {
    let tables = [
        "categories",
        "boards",
        "topics",
        "messages",
        "members",
        "membergroups",
        "attachments",
        "polls",
        "poll_choices",
        "log_polls",
        "smileys",
        "smiley_files",
        "settings",
        "permissions",
        "board_permissions",
        "board_permissions_view",
        "permission_profiles",
        "moderators",
        "moderator_groups",
        "personal_messages",
        "pm_recipients",
        "pm_labels",
        "pm_labeled_messages",
        "ban_groups",
        "ban_items",
        "log_topics",
        "log_boards",
        "log_mark_read",
        "log_notify",
        "custom_fields",
        "themes",
        "user_drafts",
        "log_reported",
        "log_reported_comments",
        "log_actions",
        "sessions",
        "custom_mod_notes",
    ];
    for t in tables {
        let _ = raw_mysql(&format!("DROP TABLE IF EXISTS `{prefix}{t}`"))
            .execute(mp)
            .await;
    }
}

async fn seed_synthetic_smf_corpus(
    mp: &MySqlPool,
    prefix: &str,
    is_smf21: bool,
    att_dir: &std::path::Path,
) {
    drop_prefixed_tables(mp, prefix).await;

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}settings` (variable VARCHAR(255) PRIMARY KEY, value TEXT NOT NULL)"
    ))
    .execute(mp)
    .await
    .expect("settings");

    let att_dir_str = att_dir.to_string_lossy().to_string();
    let upload_setting = if is_smf21 {
        serde_json::json!({ "1": att_dir_str }).to_string()
    } else {
        format!("a:1:{{i:1;s:{}:\"{}\";}}", att_dir_str.len(), att_dir_str)
    };
    let ver = if is_smf21 { "2.1.4" } else { "2.0.19" };
    for (k, v) in [
        ("smfVersion", ver),
        ("mbname", "Synthetic &amp; Clean Community"),
        ("allow_guestAccess", "1"),
        ("attachmentUploadDir", upload_setting.as_str()),
        ("recycle_enable", "1"),
        ("recycle_board", "2"),
    ] {
        raw_mysql(&format!(
            "INSERT INTO `{prefix}settings` (variable, value) VALUES (?, ?)"
        ))
        .bind(k)
        .bind(v)
        .execute(mp)
        .await
        .expect("ins setting");
    }

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}categories` (id_cat INT PRIMARY KEY, name VARCHAR(255), cat_order INT)"
    ))
    .execute(mp)
    .await
    .expect("cats");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}categories` VALUES (1, 'General &amp; News', 1)"
    ))
    .execute(mp)
    .await
    .expect("cat1");

    let tfa_req_col = if is_smf21 {
        ", tfa_required TINYINT DEFAULT 0"
    } else {
        ""
    };
    raw_mysql(&format!(
        "CREATE TABLE `{prefix}membergroups` (
            id_group INT PRIMARY KEY, group_name VARCHAR(80), description TEXT,
            online_color VARCHAR(20), min_posts INT DEFAULT -1{tfa_req_col}
        )"
    ))
    .execute(mp)
    .await
    .expect("membergroups");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}membergroups` (id_group, group_name, description, online_color, min_posts)
         VALUES (1, 'Administrator', 'Admins', '#ff0000', -1),
                (2, 'Global Moderator', 'Mods', '#00aa00', -1),
                (4, 'VIP Tier', 'Special access', '#0055ff', -1)"
    ))
    .execute(mp)
    .await
    .expect("ins mg");

    let tfa_sec_col = if is_smf21 {
        ", tfa_secret VARCHAR(64) DEFAULT ''"
    } else {
        ""
    };
    raw_mysql(&format!(
        "CREATE TABLE `{prefix}members` (
            id_member BIGINT PRIMARY KEY, member_name VARCHAR(80), real_name VARCHAR(255),
            email_address VARCHAR(255), passwd VARCHAR(255), is_activated TINYINT DEFAULT 1,
            id_group INT DEFAULT 0, additional_groups VARCHAR(255) DEFAULT '',
            posts INT DEFAULT 0, usertitle VARCHAR(255) DEFAULT '',
            signature TEXT, avatar VARCHAR(255) DEFAULT '',
            date_registered BIGINT DEFAULT 1700000000, last_login BIGINT DEFAULT 1700000100{tfa_sec_col}
        )"
    ))
    .execute(mp)
    .await
    .expect("members");

    // SMF SHA-1 hash for username "alice_smf", password "legacy-secret"
    let sha1_alice = hex::encode(Sha1::digest(b"alice_smflegacy-secret"));
    let bcrypt_bob = "$2y$10$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy";

    raw_mysql(&format!(
        "INSERT INTO `{prefix}members`
         (id_member, member_name, real_name, email_address, passwd, is_activated, id_group, additional_groups, posts, usertitle, signature, avatar)
         VALUES
         (1, 'alice_smf', 'Alice &amp; Co', 'alice@example.invalid', ?, 1, 1, '', 25, 'Founder', '[b]Alice Sig[/b]', ''),
         (2, 'bob_smf', 'Bob', 'dup@example.invalid', ?, 1, 0, '4', 10, 'Member', '', ''),
         (3, 'carol_smf', 'Carol', 'DUP@example.invalid', ?, 1, 0, '', 2, '', '', 'https://example.invalid/avatar.png')"
    ))
    .bind(&sha1_alice)
    .bind(bcrypt_bob)
    .bind(&sha1_alice)
    .execute(mp)
    .await
    .expect("ins members");

    if is_smf21 {
        raw_mysql(&format!(
            "UPDATE `{prefix}members` SET tfa_secret = 'JBSWY3DPEHPK3PXP' WHERE id_member = 1"
        ))
        .execute(mp)
        .await
        .expect("tfa");
    }

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}permission_profiles` (id_profile INT PRIMARY KEY, profile_name VARCHAR(255))"
    ))
    .execute(mp)
    .await
    .expect("pp");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}permission_profiles` VALUES (1, 'Default'), (2, 'Private Staff')"
    ))
    .execute(mp)
    .await
    .expect("ins pp");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}permissions` (id_group INT, permission VARCHAR(64), add_deny TINYINT)"
    ))
    .execute(mp)
    .await
    .expect("perms");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}permissions` VALUES (0, 'pm_read', 1), (0, 'search_posts', 1), (0, 'view_mlist', 1)"
    ))
    .execute(mp)
    .await
    .expect("ins perms");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}board_permissions` (id_group INT, id_profile INT, permission VARCHAR(64), add_deny TINYINT)"
    ))
    .execute(mp)
    .await
    .expect("bp");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}board_permissions` VALUES
         (0, 1, 'post_new', 1), (0, 1, 'post_reply_any', 1), (0, 1, 'poll_vote', 1),
         (4, 2, 'post_new', 1), (4, 2, 'post_reply_any', 1)"
    ))
    .execute(mp)
    .await
    .expect("ins bp");

    if is_smf21 {
        raw_mysql(&format!(
            "CREATE TABLE `{prefix}board_permissions_view` (id_group INT, id_board INT, deny TINYINT)"
        ))
        .execute(mp)
        .await
        .expect("bpv");
        raw_mysql(&format!(
            "INSERT INTO `{prefix}board_permissions_view` VALUES
             (-1, 1, 0), (0, 1, 0),
             (4, 2, 0)"
        ))
        .execute(mp)
        .await
        .expect("ins bpv");
    }

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}boards` (
            id_board INT PRIMARY KEY, id_cat INT, id_parent INT DEFAULT 0, id_profile INT DEFAULT 1,
            name VARCHAR(255), description TEXT, board_order INT DEFAULT 1,
            count_posts TINYINT DEFAULT 0, redirect VARCHAR(255) DEFAULT '',
            member_groups VARCHAR(255) DEFAULT '-1,0', deny_member_groups VARCHAR(255) DEFAULT ''
        )"
    ))
    .execute(mp)
    .await
    .expect("boards");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}boards`
         (id_board, id_cat, id_parent, id_profile, name, description, board_order, count_posts, member_groups, deny_member_groups)
         VALUES
         (1, 1, 0, 1, 'Public Hall', 'General chat', 1, 0, '-1,0', ''),
         (2, 1, 0, 2, 'Trash &amp; Archive', 'Recycle', 2, 1, '4', '')"
    ))
    .execute(mp)
    .await
    .expect("ins boards");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}moderators` (id_board INT, id_member INT)"
    ))
    .execute(mp)
    .await
    .expect("mods");
    raw_mysql(&format!(
        "CREATE TABLE `{prefix}moderator_groups` (id_board INT, id_group INT)"
    ))
    .execute(mp)
    .await
    .expect("mgs");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}polls` (
            id_poll BIGINT PRIMARY KEY, question VARCHAR(255), voting_locked TINYINT DEFAULT 0,
            max_votes INT DEFAULT 1, expire_time BIGINT DEFAULT 0, hide_results TINYINT DEFAULT 0,
            change_vote TINYINT DEFAULT 1, guest_vote TINYINT DEFAULT 0, id_member BIGINT DEFAULT 1
        )"
    ))
    .execute(mp)
    .await
    .expect("polls");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}polls` (id_poll, question) VALUES (1, 'Best Format?')"
    ))
    .execute(mp)
    .await
    .expect("ins poll");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}poll_choices` (id_poll BIGINT, id_choice INT, label VARCHAR(255), votes INT DEFAULT 0)"
    ))
    .execute(mp)
    .await
    .expect("pc");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}poll_choices` VALUES (1, 0, 'BBCode', 1), (1, 1, 'Markdown', 0)"
    ))
    .execute(mp)
    .await
    .expect("ins pc");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}log_polls` (id_poll BIGINT, id_member BIGINT, id_choice INT)"
    ))
    .execute(mp)
    .await
    .expect("lp");
    raw_mysql(&format!("INSERT INTO `{prefix}log_polls` VALUES (1, 2, 0)"))
        .execute(mp)
        .await
        .expect("ins lp");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}topics` (
            id_topic BIGINT PRIMARY KEY, id_board INT, is_sticky TINYINT DEFAULT 0,
            id_first_msg BIGINT, id_last_msg BIGINT, id_member_started BIGINT,
            id_poll BIGINT DEFAULT 0, num_replies INT DEFAULT 0, num_views INT DEFAULT 10,
            locked TINYINT DEFAULT 0, approved TINYINT DEFAULT 1, id_redirect_topic BIGINT DEFAULT 0
        )"
    ))
    .execute(mp)
    .await
    .expect("topics");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}topics` (id_topic, id_board, is_sticky, id_first_msg, id_last_msg, id_member_started, id_poll, num_views, id_redirect_topic)
         VALUES (10, 1, 1, 100, 101, 1, 1, 42, 0),
                (11, 1, 0, 0, 0, 1, 0, 0, 10)"
    ))
    .execute(mp)
    .await
    .expect("ins topics");

    let ip_col_type = if is_smf21 {
        "VARBINARY(16)"
    } else {
        "VARCHAR(64)"
    };
    raw_mysql(&format!(
        "CREATE TABLE `{prefix}messages` (
            id_msg BIGINT PRIMARY KEY, id_topic BIGINT, id_board INT, poster_time BIGINT,
            id_member BIGINT, subject VARCHAR(255), poster_name VARCHAR(255),
            poster_ip {ip_col_type}, body TEXT, modified_time BIGINT DEFAULT 0,
            modified_reason VARCHAR(255) DEFAULT '', approved TINYINT DEFAULT 1
        )"
    ))
    .execute(mp)
    .await
    .expect("messages");

    if is_smf21 {
        let ip_bytes = Ipv4Addr::new(198, 51, 100, 77).octets().to_vec();
        raw_mysql(&format!(
            "INSERT INTO `{prefix}messages`
             (id_msg, id_topic, id_board, poster_time, id_member, subject, poster_name, poster_ip, body)
             VALUES
             (100, 10, 1, 1700001000, 1, 'Hello &amp; Welcome', 'Alice', ?, '[b]Hello[/b] world [attach=1] [custommod]x[/custommod]'),
             (101, 10, 1, 1700002000, 2, 'Re: Hello &amp; Welcome', 'Bob', ?, '[quote author=Alice]Hello[/quote] PostgreSQL tuning reply')"
        ))
        .bind(&ip_bytes)
        .bind(&ip_bytes)
        .execute(mp)
        .await
        .expect("ins msgs 2.1");
    } else {
        raw_mysql(&format!(
            "INSERT INTO `{prefix}messages`
             (id_msg, id_topic, id_board, poster_time, id_member, subject, poster_name, poster_ip, body)
             VALUES
             (100, 10, 1, 1700001000, 1, 'Hello &amp; Welcome', 'Alice', '198.51.100.77', '[b]Hello[/b] world [attach=1] [custommod]x[/custommod]'),
             (101, 10, 1, 1700002000, 2, 'Re: Hello &amp; Welcome', 'Bob', '198.51.100.78', '[quote author=Alice]Hello[/quote] PostgreSQL tuning reply')"
        ))
        .execute(mp)
        .await
        .expect("ins msgs 2.0");
    }

    // Attachments on disk: #1 post file + #2 thumbnail + #3 avatar for Bob
    std::fs::write(att_dir.join("1_hashone"), b"PNGDATA_MAIN_ATTACHMENT").expect("w1");
    std::fs::write(att_dir.join("2_hashtwo"), b"THUMB_BYTES").expect("w2");
    std::fs::write(att_dir.join("3_hashavatar"), b"AVATAR_BYTES").expect("w3");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}attachments` (
            id_attach BIGINT PRIMARY KEY, id_thumb BIGINT DEFAULT 0, id_msg BIGINT DEFAULT 0,
            id_member BIGINT DEFAULT 0, id_folder INT DEFAULT 1, attachment_type TINYINT DEFAULT 0,
            filename VARCHAR(255), file_hash VARCHAR(64), size BIGINT DEFAULT 0,
            mime_type VARCHAR(64) DEFAULT '', width INT DEFAULT 0, height INT DEFAULT 0, downloads INT DEFAULT 0
        )"
    ))
    .execute(mp)
    .await
    .expect("att");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}attachments` VALUES
         (1, 2, 100, 1, 1, 0, 'diagram.png', 'hashone', 23, 'image/png', 100, 80, 4),
         (2, 0, 0, 0, 1, 3, 'diagram_thumb.png', 'hashtwo', 11, 'image/png', 20, 20, 0),
         (3, 0, 0, 2, 1, 1, 'avatar_2.png', 'hashavatar', 12, 'image/png', 64, 64, 0)"
    ))
    .execute(mp)
    .await
    .expect("ins att");

    // Smileys (2.0 vs 2.1 normalized smiley_files)
    if is_smf21 {
        raw_mysql(&format!(
            "CREATE TABLE `{prefix}smileys` (id_smiley INT PRIMARY KEY, code VARCHAR(32), description VARCHAR(80), smiley_order INT, hidden TINYINT DEFAULT 0)"
        ))
        .execute(mp)
        .await
        .expect("sm21");
        raw_mysql(&format!(
            "CREATE TABLE `{prefix}smiley_files` (id_smiley INT, smiley_set VARCHAR(48), filename VARCHAR(48))"
        ))
        .execute(mp)
        .await
        .expect("sf21");
        raw_mysql(&format!(
            "INSERT INTO `{prefix}smileys` VALUES (1, ':)', 'Smile', 1, 0)"
        ))
        .execute(mp)
        .await
        .expect("ins sm21");
        raw_mysql(&format!(
            "INSERT INTO `{prefix}smiley_files` VALUES (1, 'default', 'smiley.gif')"
        ))
        .execute(mp)
        .await
        .expect("ins sf21");
    } else {
        raw_mysql(&format!(
            "CREATE TABLE `{prefix}smileys` (id_smiley INT PRIMARY KEY, code VARCHAR(32), filename VARCHAR(48), description VARCHAR(80), smiley_order INT, hidden TINYINT DEFAULT 0)"
        ))
        .execute(mp)
        .await
        .expect("sm20");
        raw_mysql(&format!(
            "INSERT INTO `{prefix}smileys` VALUES (1, ':)', 'smiley.gif', 'Smile', 1, 0)"
        ))
        .execute(mp)
        .await
        .expect("ins sm20");
    }

    // PMs with BCC isolation check
    raw_mysql(&format!(
        "CREATE TABLE `{prefix}personal_messages` (
            id_pm BIGINT PRIMARY KEY, id_pm_head BIGINT, id_member_from BIGINT,
            from_name VARCHAR(255), msgtime BIGINT, subject VARCHAR(255), body TEXT
        )"
    ))
    .execute(mp)
    .await
    .expect("pm");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}personal_messages` VALUES
         (1, 1, 1, 'Alice', 1700003000, 'Secret PM', 'Hello Bob (Carol is BCC)')"
    ))
    .execute(mp)
    .await
    .expect("ins pm");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}pm_recipients` (
            id_pm BIGINT, id_member BIGINT, bcc TINYINT DEFAULT 0, is_read TINYINT DEFAULT 0, deleted TINYINT DEFAULT 0
        )"
    ))
    .execute(mp)
    .await
    .expect("pmr");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}pm_recipients` VALUES (1, 2, 0, 1, 0), (1, 3, 1, 0, 0)"
    ))
    .execute(mp)
    .await
    .expect("ins pmr");

    // Bans (2.0 octets vs 2.1 VARBINARY(16))
    raw_mysql(&format!(
        "CREATE TABLE `{prefix}ban_groups` (
            id_ban_group INT PRIMARY KEY, reason VARCHAR(255), notes TEXT,
            ban_time BIGINT, expire_time BIGINT DEFAULT 0,
            cannot_access TINYINT DEFAULT 0, cannot_post TINYINT DEFAULT 1,
            cannot_register TINYINT DEFAULT 0, cannot_login TINYINT DEFAULT 0
        )"
    ))
    .execute(mp)
    .await
    .expect("bg");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}ban_groups` VALUES (1, 'Spam subnet', '', 1700000000, 0, 0, 1, 0, 0)"
    ))
    .execute(mp)
    .await
    .expect("ins bg");

    if is_smf21 {
        raw_mysql(&format!(
            "CREATE TABLE `{prefix}ban_items` (
                id_ban_group INT, ip_low VARBINARY(16), ip_high VARBINARY(16),
                email_address VARCHAR(255) DEFAULT '', id_member BIGINT DEFAULT 0
            )"
        ))
        .execute(mp)
        .await
        .expect("bi21");
        let lo = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0)
            .octets()
            .to_vec();
        let hi = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0xffff, 0xffff, 0xffff, 0xffff)
            .octets()
            .to_vec();
        raw_mysql(&format!(
            "INSERT INTO `{prefix}ban_items` (id_ban_group, ip_low, ip_high) VALUES (1, ?, ?)"
        ))
        .bind(&lo)
        .bind(&hi)
        .execute(mp)
        .await
        .expect("ins bi21");
    } else {
        raw_mysql(&format!(
            "CREATE TABLE `{prefix}ban_items` (
                id_ban_group INT,
                ip_low1 INT DEFAULT 0, ip_low2 INT DEFAULT 0, ip_low3 INT DEFAULT 0, ip_low4 INT DEFAULT 0,
                ip_high1 INT DEFAULT 0, ip_high2 INT DEFAULT 0, ip_high3 INT DEFAULT 0, ip_high4 INT DEFAULT 0,
                email_address VARCHAR(255) DEFAULT '', id_member BIGINT DEFAULT 0
            )"
        ))
        .execute(mp)
        .await
        .expect("bi20");
        raw_mysql(&format!(
            "INSERT INTO `{prefix}ban_items` (id_ban_group, ip_low1, ip_low2, ip_low3, ip_low4, ip_high1, ip_high2, ip_high3, ip_high4)
             VALUES (1, 198, 51, 100, 0, 198, 51, 100, 255)"
        ))
        .execute(mp)
        .await
        .expect("ins bi20");
    }

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}log_topics` (id_member BIGINT, id_topic BIGINT, id_msg BIGINT, unwatched TINYINT DEFAULT 0)"
    ))
    .execute(mp)
    .await
    .expect("lt");
    raw_mysql(&format!(
        "INSERT INTO `{prefix}log_topics` VALUES (2, 10, 100, 0)"
    ))
    .execute(mp)
    .await
    .expect("ins lt");

    raw_mysql(&format!(
        "CREATE TABLE `{prefix}log_boards` (id_member BIGINT, id_board BIGINT, id_msg BIGINT)"
    ))
    .execute(mp)
    .await
    .expect("lb");
    raw_mysql(&format!(
        "CREATE TABLE `{prefix}log_mark_read` (id_member BIGINT, id_board BIGINT, id_msg BIGINT)"
    ))
    .execute(mp)
    .await
    .expect("lmr");

    // Ephemeral & third-party mod table for audit detection
    raw_mysql(&format!(
        "CREATE TABLE `{prefix}sessions` (session_id VARCHAR(64))"
    ))
    .execute(mp)
    .await
    .expect("sess");
    raw_mysql(&format!(
        "CREATE TABLE `{prefix}custom_mod_notes` (id INT PRIMARY KEY)"
    ))
    .execute(mp)
    .await
    .expect("modtbl");
}

#[sqlx::test(migrations = false)]
async fn end_to_end_smf20_and_smf21_audit_dry_run_import_delta_and_parity(pp: sqlx::PgPool) {
    let require_e2e = std::env::var("BW_REQUIRE_E2E").as_deref() == Ok("1");
    let Ok(mysql_url) = std::env::var("TEST_MYSQL_URL") else {
        assert!(
            !require_e2e,
            "BW_REQUIRE_E2E=1 is set but TEST_MYSQL_URL is missing"
        );
        eprintln!("Skipping smf_e2e_tests: TEST_MYSQL_URL not set");
        return;
    };

    for (is_21, prefix) in [(false, "smf20_"), (true, "smf21_")] {
        let tmp_att = TempDir::new().expect("att dir");
        let tmp_data = TempDir::new().expect("blob dir");
        let mp = reset_isolated_test_dbs(&mysql_url, &pp).await;
        seed_synthetic_smf_corpus(&mp, prefix, is_21, tmp_att.path()).await;

        // 1. Read-only Wave 0 Audit
        let report = audit_smf(&AuditSmfConfig {
            mysql_url: mysql_url.clone(),
            prefix: prefix.to_string(),
            attachments_dir_overrides: Vec::new(),
            custom_avatar_dir_override: None,
            bbcode_workers: Some(2),
            fail_on_missing_attach: true,
        })
        .await
        .expect("audit");

        assert_eq!(report.schema_version, 1);
        assert_eq!(
            report.source.detected_generation,
            if is_21 {
                SmfGeneration::Smf21
            } else {
                SmfGeneration::Smf20
            }
        );
        assert_eq!(report.health.counts.posts, 2);
        assert_eq!(report.health.duplicate_email_ci, 1);
        assert_eq!(report.passwords.smf_sha1, 2);
        assert_eq!(report.passwords.smf_bcrypt, 1);
        assert_eq!(report.attachments.present_ok, 3);
        assert_eq!(report.attachments.missing_files, 0);
        assert_eq!(report.bbcode_corpus.panics_count, 0);
        assert!(report.bbcode_corpus.unknown_tags.contains_key("custommod"));
        assert!(
            report
                .tables
                .unmapped_third_party
                .iter()
                .any(|t| t.name == format!("{prefix}custom_mod_notes"))
        );
        // Zero PII leaked into JSON/Markdown reports
        let report_json = serde_json::to_string(&report).expect("json");
        let report_md = report.to_markdown();
        for pii in [
            "alice_smf",
            "alice@example.invalid",
            "legacy-secret",
            "198.51.100",
        ] {
            assert!(!report_json.contains(pii), "PII '{pii}' in JSON");
            assert!(!report_md.contains(pii), "PII '{pii}' in MD");
        }

        // 2. --dry-run writes NOTHING to PostgreSQL or BlobStore
        let blob_store = LocalBlobStore::new(tmp_data.path().to_path_buf());
        let totp_key = [0x42u8; 32];
        let dry_res = import_smf(
            &ImportSmfConfig {
                mysql_url: mysql_url.clone(),
                prefix: prefix.to_string(),
                attachments_dir_overrides: Vec::new(),
                custom_avatar_dir_override: None,
                dry_run: true,
                delta: false,
                users_only: false,
                totp_key: Some(totp_key),
                ts_config: "english".to_string(),
                base_path: String::new(),
            },
            &pp,
            &blob_store,
        )
        .await
        .expect("dry run");
        assert!(dry_res.summary.dry_run);
        assert_eq!(dry_res.summary.posts, 2);
        assert_eq!(dry_res.summary.collisions.email_collisions, 1);
        let post_cnt_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM posts")
            .fetch_one(&pp)
            .await
            .expect("cnt");
        assert_eq!(post_cnt_before, 0);

        // 3. Full live import + automatic Parity Verifier
        let live_res = import_smf(
            &ImportSmfConfig {
                mysql_url: mysql_url.clone(),
                prefix: prefix.to_string(),
                attachments_dir_overrides: Vec::new(),
                custom_avatar_dir_override: None,
                dry_run: false,
                delta: false,
                users_only: false,
                totp_key: Some(totp_key),
                ts_config: "english".to_string(),
                base_path: String::new(),
            },
            &pp,
            &blob_store,
        )
        .await
        .expect("live import");
        let parity = live_res.parity.expect("parity report");
        assert!(parity.passed, "parity failures: {:?}", parity.failures);
        assert_eq!(parity.actual.posts, 2);
        assert_eq!(parity.actual.attachments, 2); // #1 post file + #3 avatar (thumb #2 merged!)
        assert_eq!(parity.actual.pm_messages, 2); // 1 non-BCC + 1 isolated BCC split

        // Check inverted count_posts, merged topic map, password verification, TOTP, and RBAC
        let (b1_cp, b2_cp, b2_rb): (bool, bool, bool) = sqlx::query_as(
            "SELECT
                (SELECT count_posts FROM boards WHERE id = 1),
                (SELECT count_posts FROM boards WHERE id = 2),
                (SELECT is_recycle_bin FROM boards WHERE id = 2)",
        )
        .fetch_one(&pp)
        .await
        .expect("board flags");
        assert!(b1_cp);
        assert!(!b2_cp);
        assert!(b2_rb);

        let merged_target: i64 = sqlx::query_scalar(
            "SELECT target_id FROM legacy_id_map WHERE source_kind = 'merged_topic' AND legacy_id = 11",
        )
        .fetch_one(&pp)
        .await
        .expect("merged");
        assert_eq!(merged_target, 10);

        // Verify SMF SHA-1 hash imported for alice_smf authenticates via bw-core::password
        let alice_hash: String = sqlx::query_scalar("SELECT password_hash FROM users WHERE id = 1")
            .fetch_one(&pp)
            .await
            .expect("alice hash");
        let outcome = verify_password(
            "alice_smf",
            &Zeroizing::new("legacy-secret".to_string()),
            &alice_hash,
            PasswordScheme::SmfSha1,
            Argon2Config::default(),
        );
        assert!(outcome.valid);
        assert!(outcome.needs_rehash);

        if is_21 {
            let enc_tfa: Vec<u8> =
                sqlx::query_scalar("SELECT secret_encrypted FROM user_totp WHERE user_id = 1")
                    .fetch_one(&pp)
                    .await
                    .expect("tfa");
            assert!(decrypt_totp_secret(&totp_key, UserId(1), &enc_tfa).is_ok());
        }

        // Verify restricted board #2 allows Bob (group 4 VIP) and denies Carol (group 0)
        let snap = RbacRepo::load_permission_snapshot(&pp).await.expect("snap");
        let eval = bw_core::rbac::PermissionEvaluator::new(&snap);
        let bob_id = RbacRepo::load_viewer_identity(&pp, UserId(2))
            .await
            .expect("bob")
            .expect("some");
        let carol_id = RbacRepo::load_viewer_identity(&pp, UserId(3))
            .await
            .expect("carol")
            .expect("some");
        assert!(eval.can_board(Some(&bob_id), "board.view", BoardId(2)));
        assert!(!eval.can_board(Some(&carol_id), "board.view", BoardId(2)));
        assert_ne!(GroupId(4).0, 0);

        // 4. Delta sync: insert post 102 + edit post 101 in MySQL, re-run with delta=true
        if is_21 {
            let ip_bytes = Ipv4Addr::new(198, 51, 100, 79).octets().to_vec();
            raw_mysql(&format!(
                "INSERT INTO `{prefix}messages`
                 (id_msg, id_topic, id_board, poster_time, id_member, subject, poster_name, poster_ip, body)
                 VALUES (102, 10, 1, 1700005000, 1, 'Delta Post', 'Alice', ?, 'Incremental delta works')"
            ))
            .bind(&ip_bytes)
            .execute(&mp)
            .await
            .expect("ins delta 21");
        } else {
            raw_mysql(&format!(
                "INSERT INTO `{prefix}messages`
                 (id_msg, id_topic, id_board, poster_time, id_member, subject, poster_name, poster_ip, body)
                 VALUES (102, 10, 1, 1700005000, 1, 'Delta Post', 'Alice', '198.51.100.79', 'Incremental delta works')"
            ))
            .execute(&mp)
            .await
            .expect("ins delta 20");
        }
        raw_mysql(&format!(
            "UPDATE `{prefix}messages` SET body = 'Edited during freeze', modified_time = 1700005005 WHERE id_msg = 101"
        ))
        .execute(&mp)
        .await
        .expect("upd delta");

        let delta_res = import_smf(
            &ImportSmfConfig {
                mysql_url: mysql_url.clone(),
                prefix: prefix.to_string(),
                attachments_dir_overrides: Vec::new(),
                custom_avatar_dir_override: None,
                dry_run: false,
                delta: true,
                users_only: false,
                totp_key: Some(totp_key),
                ts_config: "english".to_string(),
                base_path: String::new(),
            },
            &pp,
            &blob_store,
        )
        .await
        .expect("delta");
        let delta_parity = delta_res.parity.expect("delta parity");
        assert!(
            delta_parity.passed,
            "delta parity: {:?}",
            delta_parity.failures
        );
        assert_eq!(delta_parity.actual.posts, 3);
        let p101_raw: String = sqlx::query_scalar("SELECT body_raw FROM posts WHERE id = 101")
            .fetch_one(&pp)
            .await
            .expect("p101");
        assert_eq!(p101_raw, "Edited during freeze");

        drop_prefixed_tables(&mp, prefix).await;
    }
}
