use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;

use bw_core::types::PasswordScheme;
use bw_import_smf::pm::{
    RawSmfPm, RawSmfPmLabel, RawSmfPmLabeledMsg, RawSmfPmRecipient, split_smf_pms,
};
use bw_import_smf::tables::{TableBucket, classify_table};
use bw_import_smf::util::{
    ClassifiedPassword, classify_password_hash, decode_smf_entities, ip_range_to_cidrs,
    mask_dsn_password, parse_attachment_dir_arg, parse_attachment_upload_dirs, parse_smf_ip,
    resolve_attachment_path, resolve_custom_avatar_path, to_bw_password_scheme, validate_prefix,
};
use chrono::Utc;
use tempfile::TempDir;

#[test]
fn validates_prefix_and_masks_mysql_dsn() {
    assert!(validate_prefix("smf_").is_ok());
    assert!(validate_prefix("forum_21_").is_ok());
    assert!(validate_prefix("").is_err());
    assert!(validate_prefix("smf-bad").is_err());
    assert!(validate_prefix("smf_; DROP TABLE users;").is_err());

    let masked = mask_dsn_password("mysql://migrator:SuperSecret123@127.0.0.1:3306/forumdb");
    assert!(!masked.contains("SuperSecret123"));
    assert!(masked.contains("***"));
}

#[test]
fn decodes_smf_html_entities_and_classifies_hashes() {
    assert_eq!(
        decode_smf_entities("Rock &amp; Roll &lt;Test&gt; &quot;Hi&#039;s&#x21;&quot;"),
        "Rock & Roll <Test> \"Hi's!\""
    );
    assert!(!decode_smf_entities("no&#0;nul&#x00;bytes").contains('\0'));

    let bcrypt = "$2y$10$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy";
    let sha1 = "a94a8fe5ccb19ba61c4c0873d391e987982fbbd3";
    assert_eq!(classify_password_hash(bcrypt), ClassifiedPassword::Bcrypt);
    assert_eq!(
        to_bw_password_scheme(ClassifiedPassword::Bcrypt),
        PasswordScheme::SmfBcrypt
    );
    assert_eq!(classify_password_hash(sha1), ClassifiedPassword::Sha1);
    assert_eq!(
        to_bw_password_scheme(ClassifiedPassword::Sha1),
        PasswordScheme::SmfSha1
    );
    assert_eq!(
        classify_password_hash(""),
        ClassifiedPassword::EmptyOrDisabled
    );
    assert_eq!(
        classify_password_hash("legacy_md5_short"),
        ClassifiedPassword::Unknown
    );
}

#[test]
fn parses_all_attachment_dir_formats_and_resolves_disk_files() {
    let tmp = TempDir::new().expect("tmp");
    let f1 = tmp.path().join("att1");
    let f2 = tmp.path().join("att2");
    std::fs::create_dir_all(&f1).expect("f1");
    std::fs::create_dir_all(&f2).expect("f2");

    // 1. Plain path + CLI override
    let cli = vec![parse_attachment_dir_arg(&format!("2={}", f2.display())).expect("arg")];
    let plain_dirs = parse_attachment_upload_dirs(Some(&f1.display().to_string()), &cli);
    assert_eq!(plain_dirs.get(&1), Some(&f1));
    assert_eq!(plain_dirs.get(&2), Some(&f2));

    // 2. JSON map (SMF 2.1)
    let json_raw = serde_json::json!({
        "1": f1.display().to_string(),
        "2": f2.display().to_string(),
    })
    .to_string();
    let json_dirs = parse_attachment_upload_dirs(Some(&json_raw), &[]);
    assert_eq!(json_dirs.get(&1), Some(&f1));
    assert_eq!(json_dirs.get(&2), Some(&f2));

    // 3. PHP serialized map (SMF 2.0/2.1)
    let p1 = f1.display().to_string();
    let p2 = f2.display().to_string();
    let php_raw = format!(
        "a:2:{{i:1;s:{}:\"{}\";i:2;s:{}:\"{}\";}}",
        p1.len(),
        p1,
        p2.len(),
        p2
    );
    let php_dirs = parse_attachment_upload_dirs(Some(&php_raw), &[]);
    assert_eq!(php_dirs.get(&1), Some(&f1));
    assert_eq!(php_dirs.get(&2), Some(&f2));

    // Disk file resolution candidate order: hash, .dat fallback, legacy unhashed
    std::fs::write(f1.join("10_deadbeef"), b"ok1").expect("w1");
    std::fs::write(f2.join("11_cafebabe.dat"), b"ok2").expect("w2");
    std::fs::write(f1.join("12_old_photo.jpg"), b"ok3").expect("w3");

    assert_eq!(
        resolve_attachment_path(&php_dirs, 1, 10, "deadbeef", "file.png"),
        Some(f1.join("10_deadbeef"))
    );
    assert_eq!(
        resolve_attachment_path(&php_dirs, 2, 11, "cafebabe", "file.png"),
        Some(f2.join("11_cafebabe.dat"))
    );
    assert_eq!(
        resolve_attachment_path(&php_dirs, 1, 12, "", "old photo.jpg"),
        Some(f1.join("12_old_photo.jpg"))
    );
    assert_eq!(
        resolve_attachment_path(&php_dirs, 1, 99, "missing", "none.bin"),
        None::<PathBuf>
    );

    // Custom avatar directory resolution (direct filename, path traversal rejection, fallback)
    let avs = tmp.path().join("avs");
    std::fs::create_dir_all(&avs).expect("avs");
    std::fs::write(avs.join("avatar_7_1700000000.png"), b"png").expect("av1");
    assert_eq!(
        resolve_custom_avatar_path(
            Some(&avs),
            &php_dirs,
            1,
            55,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "avatar_7_1700000000.png"
        ),
        Some(avs.join("avatar_7_1700000000.png"))
    );
    // Path traversal attempt must not escape custom_avatar_dir
    assert_eq!(
        resolve_custom_avatar_path(Some(&avs), &php_dirs, 1, 56, "", "../att1/10_deadbeef"),
        None::<PathBuf>
    );
    // Falls back to attachmentUploadDir when not in custom_avatar_dir
    assert_eq!(
        resolve_custom_avatar_path(Some(&avs), &php_dirs, 1, 10, "deadbeef", "file.png"),
        Some(f1.join("10_deadbeef"))
    );
}

#[test]
fn parses_smf_ips_and_decomposes_ranges_to_minimal_cidrs() {
    // ASCII IPv4 (SMF 2.0) + packed binary IPv4/IPv6 (SMF 2.1)
    assert_eq!(
        parse_smf_ip(b"198.51.100.42", false),
        Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 42)))
    );
    assert_eq!(
        parse_smf_ip(&[198, 51, 100, 42], true),
        Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 42)))
    );
    let v6 = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
    assert_eq!(parse_smf_ip(&v6.octets(), true), Some(IpAddr::V6(v6)));

    // Minimal CIDR range: 198.51.100.0 - 198.51.100.255 -> exactly 198.51.100.0/24
    let cidrs = ip_range_to_cidrs(
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, 0)),
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, 255)),
    );
    assert_eq!(cidrs.len(), 1);
    assert_eq!(cidrs[0].to_string(), "198.51.100.0/24");

    // Non-aligned range 203.0.113.10 - 203.0.113.13 -> /31 (10-11) + /31 (12-13)
    let split_cidrs = ip_range_to_cidrs(
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10)),
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, 13)),
    );
    let strs: Vec<String> = split_cidrs.iter().map(ToString::to_string).collect();
    assert_eq!(strs, vec!["203.0.113.10/31", "203.0.113.12/31"]);
}

#[test]
fn splits_pm_threads_on_bcc_and_recipient_set_changes() {
    let now = Utc::now();
    let msgs = vec![
        RawSmfPm {
            id_pm: 1,
            id_pm_head: 1,
            id_member_from: 10,
            from_name: "alice".to_string(),
            created_at: now,
            subject: "Group Plan".to_string(),
            body: "Msg 1: Alice -> Bob + BCC Carol".to_string(),
            ip_addr: None,
        },
        RawSmfPm {
            id_pm: 2,
            id_pm_head: 1,
            id_member_from: 20,
            from_name: "bob".to_string(),
            created_at: now,
            subject: "Re: Group Plan".to_string(),
            body: "Msg 2: Bob replies adding Dave".to_string(),
            ip_addr: None,
        },
    ];
    let recips = vec![
        RawSmfPmRecipient {
            id_pm: 1,
            id_member: 20,
            bcc: false,
            is_read: true,
            deleted: false,
        },
        RawSmfPmRecipient {
            id_pm: 1,
            id_member: 30,
            bcc: true,
            is_read: false,
            deleted: false,
        },
        RawSmfPmRecipient {
            id_pm: 2,
            id_member: 10,
            bcc: false,
            is_read: false,
            deleted: false,
        },
        RawSmfPmRecipient {
            id_pm: 2,
            id_member: 40,
            bcc: false,
            is_read: false,
            deleted: false,
        },
    ];
    let labels = vec![RawSmfPmLabel {
        id_label: 5,
        id_member: 30,
        name: "Important".to_string(),
    }];
    let labeled = vec![RawSmfPmLabeledMsg {
        id_label: 5,
        id_pm: 1,
        id_member: 30,
    }];

    let out = split_smf_pms(&msgs, &recips, &labels, &labeled, 1, 1);

    // Expect 3 conversations: (10,20) for msg 1; isolated BCC (10,30) for msg 1; (10,20,40) for msg 2.
    assert_eq!(out.conversations.len(), 3);
    assert_eq!(out.messages.len(), 3);

    // Find Carol (30)'s isolated conversation — verify Dave (40) and Bob (20) are NOT in it.
    let carol_part = out
        .participants
        .iter()
        .find(|p| p.user_id == 30)
        .expect("carol");
    let carol_peers: Vec<i64> = out
        .participants
        .iter()
        .filter(|p| p.conversation_id == carol_part.conversation_id)
        .map(|p| p.user_id)
        .collect();
    assert_eq!(carol_peers, vec![10, 30]);
    assert_eq!(out.conversation_labels.len(), 1);
    assert_eq!(
        out.conversation_labels[0].conversation_id,
        carol_part.conversation_id
    );
}

#[test]
fn classifies_stock_and_third_party_tables() {
    assert_eq!(
        classify_table("smf_", "smf_messages"),
        TableBucket::Wave1Core
    );
    assert_eq!(
        classify_table("smf_", "smf_personal_messages"),
        TableBucket::Wave2Interactive
    );
    assert_eq!(
        classify_table("smf_", "smf_log_activity"),
        TableBucket::OptionalPlugin
    );
    assert_eq!(
        classify_table("smf_", "smf_sessions"),
        TableBucket::SkippedEphemeral
    );
    assert_eq!(
        classify_table("smf_", "smf_log_search_words"),
        TableBucket::SkippedEphemeral
    );
    assert_eq!(
        classify_table("smf_", "smf_custom_mod_extra"),
        TableBucket::UnmappedThirdParty
    );
}
