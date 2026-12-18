//! Pure RFC 6238 TOTP (SHA-1, 6 digits, 30s step), crypto-agile dual-AEAD secret encryption,
//! and single-use recovery code helpers.

use hmac::{Hmac, Mac};
use rand::RngCore;
use rand::rngs::OsRng;
use sha1::Sha1;
use sha2::Sha256;
use subtle::ConstantTimeEq as _;
use thiserror::Error;

use crate::crypto::{SecretCipherSuite, SecretKeyring, decrypt_any_version, encrypt_v2_cascade};
use crate::types::UserId;

pub const TOTP_PERIOD_SECS: u64 = 30;
pub const RECOVERY_CODE_COUNT: usize = 10;

const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const RECOVERY_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";

#[derive(Debug, Error)]
pub enum TotpError {
    #[error("AEAD encryption failed")]
    EncryptionFailed,
    #[error("AEAD decryption failed or key mismatch")]
    DecryptionFailed,
}

#[must_use]
pub fn generate_totp_secret() -> [u8; 20] {
    let mut secret = [0u8; 20];
    OsRng.fill_bytes(&mut secret);
    secret
}

/// Encodes raw bytes as uppercase unpadded RFC 4648 Base32.
#[must_use]
pub fn base32_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() * 8).div_ceil(5));
    let mut buffer: u32 = 0;
    let mut bits_left: u8 = 0;

    for &byte in data {
        buffer = (buffer << 8) | u32::from(byte);
        bits_left += 8;
        while bits_left >= 5 {
            bits_left -= 5;
            let idx = ((buffer >> bits_left) & 0x1F) as usize;
            out.push(char::from(BASE32_ALPHABET[idx]));
        }
    }

    if bits_left > 0 {
        let idx = ((buffer << (5 - bits_left)) & 0x1F) as usize;
        out.push(char::from(BASE32_ALPHABET[idx]));
    }
    out
}

/// Computes the 6-digit RFC 6238 HMAC-SHA1 TOTP code for `time_step`.
#[must_use]
pub fn totp_code_at(secret: &[u8], time_step: u64) -> String {
    type HmacSha1 = Hmac<Sha1>;
    let Ok(mut mac) = <HmacSha1 as Mac>::new_from_slice(secret) else {
        return "000000".to_string();
    };
    mac.update(&time_step.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = usize::from(digest[digest.len() - 1] & 0x0f);
    let bin = (u32::from(digest[offset] & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    let otp = bin % 1_000_000;
    format!("{otp:06}")
}

/// Verifies a 6-digit TOTP code against `now_unix_secs` with `±1` step skew and
/// rejects any matched step `<= last_used_time_step` to prevent intra-window replay.
#[must_use]
pub fn verify_totp_code(
    secret: &[u8],
    submitted: &str,
    now_unix_secs: u64,
    last_used_time_step: Option<i64>,
) -> Option<i64> {
    let trimmed = submitted.trim().replace(' ', "");
    if trimmed.len() != 6 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    let current_step = now_unix_secs / TOTP_PERIOD_SECS;
    for delta in [-1i64, 0, 1] {
        let step_i64 = i64::try_from(current_step).ok()?.saturating_add(delta);
        if step_i64 < 0 {
            continue;
        }
        if let Some(last_used) = last_used_time_step
            && step_i64 <= last_used
        {
            continue;
        }
        let expected = totp_code_at(secret, step_i64 as u64);
        if bool::from(expected.as_bytes().ct_eq(trimmed.as_bytes())) {
            return Some(step_i64);
        }
    }
    None
}

#[must_use]
pub fn build_otpauth_uri(issuer: &str, account: &str, secret: &[u8]) -> String {
    let secret_b32 = base32_encode(secret);
    let clean_issuer = pct_encode(issuer);
    let clean_account = pct_encode(account);
    format!(
        "otpauth://totp/{clean_issuer}:{clean_account}?secret={secret_b32}&issuer={clean_issuer}&algorithm=SHA1&digits=6&period=30"
    )
}

/// Computes the AAD binding a TOTP secret to `user_id`.
#[must_use]
pub fn totp_aad(user_id: UserId) -> String {
    format!("bw:totp:v1:{}", user_id.0)
}

/// Encrypts raw TOTP secret bytes bound to `user_id` via AAD using `v2:` Dual-AEAD Cascade
/// (`XChaCha20-Poly1305` wrapping `AES-256-GCM`).
pub fn encrypt_totp_secret(
    key: &[u8; 32],
    user_id: UserId,
    secret: &[u8],
) -> Result<Vec<u8>, TotpError> {
    let aad = totp_aad(user_id);
    encrypt_v2_cascade(key, aad.as_bytes(), secret).map_err(|_| TotpError::EncryptionFailed)
}

/// Encrypts raw TOTP secret bytes using a crypto-agile `SecretKeyring`.
pub fn encrypt_totp_secret_with_keyring(
    keyring: &SecretKeyring,
    user_id: UserId,
    secret: &[u8],
) -> Result<Vec<u8>, TotpError> {
    let aad = totp_aad(user_id);
    keyring
        .encrypt(aad.as_bytes(), secret)
        .map_err(|_| TotpError::EncryptionFailed)
}

/// Decrypts and verifies AAD-bound TOTP secret bytes (supports both `v2:` Cascade and legacy `v1:`).
pub fn decrypt_totp_secret(
    key: &[u8; 32],
    user_id: UserId,
    blob: &[u8],
) -> Result<Vec<u8>, TotpError> {
    let aad = totp_aad(user_id);
    decrypt_any_version(key, aad.as_bytes(), blob).map_err(|_| TotpError::DecryptionFailed)
}

/// Decrypts TOTP secret bytes using a multi-key `SecretKeyring`, returning `(secret, needs_reencrypt)`.
pub fn decrypt_totp_secret_with_keyring(
    keyring: &SecretKeyring,
    user_id: UserId,
    blob: &[u8],
) -> Result<(Vec<u8>, bool), TotpError> {
    let aad = totp_aad(user_id);
    let (pt, needs_reencrypt) = keyring
        .decrypt_with_status(aad.as_bytes(), blob)
        .map_err(|_| TotpError::DecryptionFailed)?;
    Ok((pt.to_vec(), needs_reencrypt))
}

/// Constructs a default dual-AEAD cascade keyring from a single 32-byte key.
#[must_use]
pub fn single_key_totp_keyring(key: [u8; 32]) -> SecretKeyring {
    SecretKeyring::single(key, SecretCipherSuite::CascadeAes256GcmXChaCha20V2)
}

/// Generates 10 high-entropy (`12 * 5 = 60` bits each) single-use recovery codes (`XXXX-XXXX-XXXX`).
#[must_use]
pub fn generate_recovery_codes() -> Vec<String> {
    let mut out = Vec::with_capacity(RECOVERY_CODE_COUNT);
    for _ in 0..RECOVERY_CODE_COUNT {
        let mut raw = [0u8; 12];
        OsRng.fill_bytes(&mut raw);
        let mut code = String::with_capacity(14);
        for (i, &b) in raw.iter().enumerate() {
            if i == 4 || i == 8 {
                code.push('-');
            }
            code.push(char::from(RECOVERY_ALPHABET[usize::from(b & 0x1f)]));
        }
        out.push(code);
    }
    out
}

/// Normalizes a submitted recovery code to uppercase ASCII alphanumerics.
/// Returns `Some(normalized)` only when the normalized code is exactly 12 characters.
#[must_use]
pub fn normalize_recovery_code(code: &str) -> Option<String> {
    let normalized: String = code
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if normalized.len() == 12 {
        Some(normalized)
    } else {
        None
    }
}

/// Computes a legacy v1 HMAC-SHA256 hex digest of a normalized recovery code.
#[must_use]
pub fn hash_recovery_code(key: &[u8; 32], code: &str) -> String {
    let normalized: String = code
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    type HmacSha256 = Hmac<Sha256>;
    match <HmacSha256 as Mac>::new_from_slice(key) {
        Ok(mut mac) => {
            mac.update(b"bw:recovery:v1:");
            mac.update(normalized.as_bytes());
            hex::encode(mac.finalize().into_bytes())
        }
        Err(_) => String::new(),
    }
}

/// Computes a user-bound v2 HMAC-SHA256 hex digest of a normalized recovery code.
#[must_use]
pub fn hash_recovery_code_v2(key: &[u8; 32], user_id: UserId, code: &str) -> String {
    let normalized: String = code
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    type HmacSha256 = Hmac<Sha256>;
    match <HmacSha256 as Mac>::new_from_slice(key) {
        Ok(mut mac) => {
            mac.update(b"bw:recovery:v2:");
            mac.update(&user_id.0.to_be_bytes());
            mac.update(b":");
            mac.update(normalized.as_bytes());
            hex::encode(mac.finalize().into_bytes())
        }
        Err(_) => String::new(),
    }
}

/// Returns candidate recovery code hashes across every key in `keyring` (v2 user-bound first,
/// then legacy v1) so key rotation never invalidates existing users' printed recovery codes.
#[must_use]
pub fn recovery_code_candidate_hashes(
    keyring: &SecretKeyring,
    user_id: UserId,
    code: &str,
) -> Vec<String> {
    let Some(normalized) = normalize_recovery_code(code) else {
        return Vec::new();
    };
    let keys = keyring.all_key_bytes();
    let mut out = Vec::with_capacity(keys.len() * 2);
    for key in &keys {
        out.push(hash_recovery_code_v2(key, user_id, &normalized));
    }
    for key in &keys {
        out.push(hash_recovery_code(key, &normalized));
    }
    out
}

fn pct_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}
