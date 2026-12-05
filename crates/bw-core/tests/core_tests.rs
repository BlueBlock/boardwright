use std::collections::{HashMap, HashSet};
use std::net::IpAddr;

use chrono::{Duration, Utc};
use sha1::{Digest as _, Sha1};
use zeroize::Zeroizing;

use bw_core::blob::{
    attachment_storage_key, avatar_storage_key, thumbnail_storage_key, validate_storage_key,
};
use bw_core::password::{
    Argon2Config, hash_password, validate_password_policy, validate_username, verify_password,
};
use bw_core::rbac::{PermissionEffect, PermissionEvaluator, PermissionSnapshot, ViewerIdentity};
use bw_core::read_state::{
    clamp_cutoff_post_id, effective_read_post_id, is_pm_unread, is_topic_unread,
    rollup_board_unread, should_advance_topic_read,
};
use bw_core::ssrf::is_publicly_routable_ip;
use bw_core::totp::{
    build_otpauth_uri, decrypt_totp_secret, encrypt_totp_secret, generate_recovery_codes,
    generate_totp_secret, hash_recovery_code, totp_code_at, verify_totp_code,
};
use bw_core::types::{
    AccountStatus, AttachmentId, BoardId, GUEST_GROUP_ID, GroupId, PasswordScheme, PmMessageId,
    PostId, REGISTERED_GROUP_ID, UserId,
};

fn make_user(id: i64, primary: GroupId) -> ViewerIdentity {
    ViewerIdentity {
        id: UserId(id),
        status: AccountStatus::Active,
        is_admin: false,
        is_staff: false,
        has_full_ban: false,
        has_post_only_ban: false,
        primary_group_id: primary,
        effective_group_ids: vec![],
        moderated_boards: HashSet::new(),
    }
}

#[test]
fn rbac_enforces_private_mode_deny_wins_admin_bypass_and_board_mod() {
    let mut snap = PermissionSnapshot {
        allow_guest_access: false,
        global_rules: HashMap::new(),
        board_profiles: HashMap::from([(BoardId(10), 1)]),
        board_rules: HashMap::new(),
    };
    snap.board_rules.insert(
        (1, GUEST_GROUP_ID, "board.view".to_string()),
        PermissionEffect::Allow,
    );
    snap.board_rules.insert(
        (1, REGISTERED_GROUP_ID, "board.view".to_string()),
        PermissionEffect::Allow,
    );
    snap.board_rules.insert(
        (1, REGISTERED_GROUP_ID, "post.reply".to_string()),
        PermissionEffect::Allow,
    );
    // Muted group explicitly denies post.reply
    let muted_group = GroupId(50);
    snap.board_rules.insert(
        (1, muted_group, "post.reply".to_string()),
        PermissionEffect::Deny,
    );

    let eval = PermissionEvaluator::new(&snap);

    // Private forum mode blocks guests even when board rule says Allow
    assert!(!eval.can_board(None, "board.view", BoardId(10)));

    // Normal member can view & reply
    let member = make_user(2, REGISTERED_GROUP_ID);
    assert!(eval.can_board(Some(&member), "board.view", BoardId(10)));
    assert!(eval.can_board(Some(&member), "post.reply", BoardId(10)));
    assert!(!eval.can_board(Some(&member), "mod.lock_any", BoardId(10)));

    // Deny-wins overrides registered member Allow
    let mut muted_member = make_user(3, REGISTERED_GROUP_ID);
    muted_member.effective_group_ids.push(muted_group);
    assert!(eval.can_board(Some(&muted_member), "board.view", BoardId(10)));
    assert!(!eval.can_board(Some(&muted_member), "post.reply", BoardId(10)));

    // Board moderator gets moderator bundle on assigned board, unless explicitly Denied
    let mut board_mod = make_user(4, REGISTERED_GROUP_ID);
    board_mod.moderated_boards.insert(BoardId(10));
    assert!(eval.can_board(Some(&board_mod), "mod.lock_any", BoardId(10)));
    assert!(eval.can_board(Some(&board_mod), "mod.reply_ban", BoardId(10)));
    assert!(!eval.can_board(Some(&board_mod), "mod.hard_purge", BoardId(10)));

    // Topic reply ban blocks replying even when user has post.reply
    let now = Utc::now();
    assert!(!eval.can_reply_to_topic(
        Some(&member),
        BoardId(10),
        false,
        Some(Some(now + Duration::hours(2))),
        now
    ));
    // Expired topic reply ban allows replying again
    assert!(eval.can_reply_to_topic(
        Some(&member),
        BoardId(10),
        false,
        Some(Some(now - Duration::minutes(1))),
        now
    ));

    // Admin bypasses denials
    let mut admin = make_user(1, GroupId(1));
    admin.is_admin = true;
    admin.effective_group_ids.push(muted_group);
    assert!(eval.can_board(Some(&admin), "post.reply", BoardId(10)));
    assert!(eval.can_board(Some(&admin), "mod.hard_purge", BoardId(10)));
}

#[test]
fn read_state_three_tier_cutoff_and_stale_tab_race() {
    let eff = effective_read_post_id(PostId(10), Some(PostId(100)), Some(PostId(50)));
    assert_eq!(eff, PostId(100));

    // Stale-tab Mark Read race: user saw up to 100, post 101 arrived concurrently
    let clamped = clamp_cutoff_post_id(PostId(100), PostId(101)).expect("non-negative");
    assert_eq!(clamped, PostId(100));
    assert!(is_topic_unread(Some(PostId(101)), clamped, false));
    assert!(!is_topic_unread(Some(PostId(100)), clamped, false));

    // Unwatched topic is never unread
    assert!(!is_topic_unread(Some(PostId(999)), PostId(10), true));

    // Tampered future cutoff is rejected or clamped
    assert_eq!(clamp_cutoff_post_id(PostId(-5), PostId(500)), None);
    assert_eq!(
        clamp_cutoff_post_id(PostId(i64::MAX), PostId(500)),
        Some(PostId(500))
    );

    // Multi-page partial read only advances when page max exceeds effective read
    assert!(should_advance_topic_read(Some(PostId(120)), PostId(100)));
    assert!(!should_advance_topic_read(Some(PostId(90)), PostId(100)));

    // Sub-board unread rollup only walks accessible boards
    let boards = vec![
        (BoardId(1), None),
        (BoardId(2), Some(BoardId(1))),
        (BoardId(3), Some(BoardId(2))),
    ];
    let direct = HashSet::from([BoardId(3)]);
    let rolled = rollup_board_unread(&boards, &direct);
    assert_eq!(rolled, HashSet::from([BoardId(1), BoardId(2), BoardId(3)]));

    // PM unread respects joined_at_pm_id fence
    assert!(!is_pm_unread(
        Some(PmMessageId(50)),
        PmMessageId(50),
        PmMessageId(0),
        false
    ));
    assert!(is_pm_unread(
        Some(PmMessageId(51)),
        PmMessageId(50),
        PmMessageId(0),
        false
    ));
}

#[test]
fn password_hashing_and_legacy_smf_upgrade_paths() {
    assert!(validate_password_policy("short").is_err());
    assert!(validate_password_policy("a_strong_passphrase_123").is_ok());

    let pw = Zeroizing::new("correct-horse-battery-staple".to_string());
    let cfg = Argon2Config::default();

    // Native Argon2id does not need rehash
    let argon_hash = hash_password(&pw, cfg).expect("argon2 hash succeeds");
    let res = verify_password("ada_l", &pw, &argon_hash, PasswordScheme::Argon2id, cfg);
    assert!(res.valid);
    assert!(!res.needs_rehash);

    // Wrong password fails
    let wrong = Zeroizing::new("wrong-password-attempt".to_string());
    let res_bad = verify_password("ada_l", &wrong, &argon_hash, PasswordScheme::Argon2id, cfg);
    assert!(!res_bad.valid);
    assert!(!res_bad.needs_rehash);

    // Legacy SMF 2.0 SHA-1: sha1(lowercase_utf8(username) + raw_password)
    let mut hasher = Sha1::new();
    hasher.update("ada_l".as_bytes());
    hasher.update(pw.as_bytes());
    let sha1_hex = hex::encode(hasher.finalize());
    let res_sha1 = verify_password("Ada_L", &pw, &sha1_hex, PasswordScheme::SmfSha1, cfg);
    assert!(res_sha1.valid);
    assert!(res_sha1.needs_rehash);

    // Legacy SMF 2.1 bcrypt ($2y$)
    let bcrypt_hash = bcrypt::hash(pw.as_str(), 4).expect("bcrypt hash");
    let res_bcrypt = verify_password("ada_l", &pw, &bcrypt_hash, PasswordScheme::SmfBcrypt, cfg);
    assert!(res_bcrypt.valid);
    assert!(res_bcrypt.needs_rehash);
}

#[test]
fn ssrf_blocks_private_loopback_metadata_and_ipv4_mapped_v6() {
    let blocked: [&str; 9] = [
        "127.0.0.1",
        "10.0.0.5",
        "172.16.4.1",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "::1",
        "fe80::1",
        "::ffff:127.0.0.1",
    ];
    for s in blocked {
        let ip: IpAddr = s.parse().expect("valid ip literal");
        assert!(!is_publicly_routable_ip(ip), "expected blocked IP: {s}");
    }

    let allowed: [&str; 2] = ["93.184.216.34", "2606:2800:220:1:248:1893:25c8:1946"];
    for s in allowed {
        let ip: IpAddr = s.parse().expect("valid ip literal");
        assert!(is_publicly_routable_ip(ip), "expected public IP: {s}");
    }
}

#[test]
fn blob_keys_are_sharded_and_reject_traversal() {
    let hex = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
    assert_eq!(
        attachment_storage_key(AttachmentId(42), hex),
        "attachments/ab/cd/42_abcdef0123456789"
    );
    assert_eq!(
        thumbnail_storage_key(AttachmentId(42), hex),
        "thumbnails/ab/cd/42_abcdef0123456789.webp"
    );
    assert_eq!(
        avatar_storage_key(UserId(7), hex),
        "avatars/ab/cd/u7_abcdef0123456789.webp"
    );
    assert!(validate_storage_key("attachments/ab/cd/42_abcdef0123456789").is_ok());
    assert!(validate_storage_key("../secret").is_err());
    assert!(validate_storage_key("/etc/passwd").is_err());
    assert!(validate_storage_key("a\\b").is_err());
}

#[test]
fn totp_replay_guard_aead_and_recovery_codes() {
    let key = [42u8; 32];
    let secret = generate_totp_secret();
    let uid = UserId(7);

    let enc = encrypt_totp_secret(&key, uid, &secret).expect("encrypt totp");
    assert_eq!(
        decrypt_totp_secret(&key, uid, &enc).expect("decrypt"),
        secret
    );
    // Wrong user_id fails AAD verification
    assert!(decrypt_totp_secret(&key, UserId(8), &enc).is_err());

    let uri = build_otpauth_uri("Boardwright Forum", "ada_l", &secret);
    assert!(uri.starts_with("otpauth://totp/Boardwright%20Forum:ada_l?secret="));

    let step = 55_000_u64;
    let now = step * 30 + 5;
    let code = totp_code_at(&secret, step);
    let matched = verify_totp_code(&secret, &code, now, None).expect("valid totp");
    assert_eq!(matched, 55_000);
    // Replaying same step must be rejected
    assert!(verify_totp_code(&secret, &code, now + 5, Some(matched)).is_none());
    // Skew ±1 step works
    let prev_code = totp_code_at(&secret, step - 1);
    assert_eq!(
        verify_totp_code(&secret, &prev_code, now, None),
        Some(54_999)
    );

    let recovery = generate_recovery_codes();
    assert_eq!(recovery.len(), 10);
    let h1 = hash_recovery_code(&key, &recovery[0]);
    let h2 = hash_recovery_code(&key, &recovery[0].replace('-', "").to_ascii_lowercase());
    assert_eq!(h1, h2);
}

#[test]
fn username_and_password_policy_validation() {
    assert!(validate_username("ada_l").is_ok());
    assert!(validate_username("ab").is_err());
    assert!(validate_username("_bad").is_err());
    assert!(validate_username("bad name").is_err());
    assert!(bw_core::password::validate_password_policy("password123").is_err());
    assert!(bw_core::password::validate_password_policy("short").is_err());
    assert!(bw_core::password::validate_password_policy("a-strong-passphrase-42").is_ok());
}

#[test]
fn dual_cipher_cascade_and_keyring_rotation_work() {
    use bw_core::crypto::{SecretCipherSuite, SecretKeyring, encrypt_v1};

    let old_key = [0x11_u8; 32];
    let new_key = [0x22_u8; 32];
    let aad = b"bw:test:aad";
    let secret = b"top-secret-material-42";

    // Legacy v1 ciphertext encrypted under old_key
    let v1_blob = encrypt_v1(&old_key, aad, secret).expect("encrypt v1");
    assert!(v1_blob.starts_with(b"v1:"));

    // Keyring configured with new_key active + old_key fallback in Cascade v2 mode
    let ring = SecretKeyring::from_config(
        &format!("v2:{},v1:{}", hex::encode(new_key), hex::encode(old_key)),
        &[],
        SecretCipherSuite::CascadeAes256GcmXChaCha20V2,
    )
    .expect("build keyring");

    // Decrypting legacy v1 blob succeeds and flags needs_reencrypt = true
    let (pt_old, needs_reencrypt) = ring
        .decrypt_with_status(aad, &v1_blob)
        .expect("decrypt legacy v1 via fallback");
    assert_eq!(pt_old.as_slice(), secret);
    assert!(needs_reencrypt);

    // New encryption produces v2 Dual-AEAD Cascade (XChaCha20-Poly1305 wrapping AES-256-GCM)
    let v2_blob = ring.encrypt(aad, secret).expect("encrypt v2 cascade");
    assert!(v2_blob.starts_with(b"v2:"));
    let (pt_new, needs_reencrypt_new) = ring
        .decrypt_with_status(aad, &v2_blob)
        .expect("decrypt v2 cascade");
    assert_eq!(pt_new.as_slice(), secret);
    assert!(!needs_reencrypt_new);

    // Tampering with ciphertext or AAD fails authentication
    let mut tampered = v2_blob.clone();
    if let Some(last) = tampered.last_mut() {
        *last ^= 0xFF;
    }
    assert!(ring.decrypt_with_status(aad, &tampered).is_err());
    assert!(ring.decrypt_with_status(b"wrong-aad", &v2_blob).is_err());
}
