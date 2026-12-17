//! Argon2id password hashing + transparent legacy SMF (`$2y$` bcrypt & salted SHA-1) verification.

use argon2::password_hash::SaltString;
use argon2::{Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version};
use rand::rngs::OsRng;
use sha1::{Digest as _, Sha1};
use subtle::ConstantTimeEq as _;
use thiserror::Error;
use zeroize::Zeroizing;

use crate::types::PasswordScheme;

#[derive(Debug, Error)]
pub enum PasswordError {
    #[error("password must be between 10 and 128 bytes and not on the common-password list")]
    PolicyViolation,
    #[error("username must be 3-32 characters [A-Za-z0-9._-] and start with a letter or digit")]
    InvalidUsername,
    #[error("failed to hash password: {0}")]
    HashingFailed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyOutcome {
    pub valid: bool,
    pub needs_rehash: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Argon2Config {
    pub memory_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
}

impl Default for Argon2Config {
    fn default() -> Self {
        Self {
            memory_kib: 19_456,
            iterations: 2,
            parallelism: 1,
        }
    }
}

pub fn validate_username(username: &str) -> Result<(), PasswordError> {
    let trimmed = username.trim();
    if trimmed.len() != username.len() || !(3..=32).contains(&trimmed.len()) {
        return Err(PasswordError::InvalidUsername);
    }
    let mut bytes = trimmed.bytes();
    let Some(first) = bytes.next() else {
        return Err(PasswordError::InvalidUsername);
    };
    if !first.is_ascii_alphanumeric() {
        return Err(PasswordError::InvalidUsername);
    }
    if !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-') {
        return Err(PasswordError::InvalidUsername);
    }
    Ok(())
}

pub fn validate_password_policy(password: &str) -> Result<(), PasswordError> {
    let len = password.len();
    if !(10..=128).contains(&len) {
        return Err(PasswordError::PolicyViolation);
    }
    let lower = password.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "password123"
            | "password1234"
            | "1234567890"
            | "12345678901"
            | "qwerty12345"
            | "letmein1234"
            | "admin12345"
            | "boardwright"
    ) {
        return Err(PasswordError::PolicyViolation);
    }
    Ok(())
}

pub fn hash_password(
    password: &Zeroizing<String>,
    cfg: Argon2Config,
) -> Result<String, PasswordError> {
    if password.len() > 128 {
        return Err(PasswordError::PolicyViolation);
    }
    let params = Params::new(cfg.memory_kib, cfg.iterations, cfg.parallelism, Some(32))
        .map_err(|e| PasswordError::HashingFailed(e.to_string()))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let salt = SaltString::generate(&mut OsRng);
    argon2
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| PasswordError::HashingFailed(e.to_string()))
}

/// Verifies a submitted password against `stored_hash` under `scheme`, signaling whether a
/// transparent Argon2id upgrade is required on successful login.
pub fn verify_password(
    username: &str,
    password: &Zeroizing<String>,
    stored_hash: &str,
    scheme: PasswordScheme,
    cfg: Argon2Config,
) -> VerifyOutcome {
    if password.len() > 128 {
        return VerifyOutcome {
            valid: false,
            needs_rehash: false,
        };
    }

    match scheme {
        PasswordScheme::Disabled => VerifyOutcome {
            valid: false,
            needs_rehash: false,
        },
        PasswordScheme::Argon2id => {
            let Ok(parsed) = PasswordHash::new(stored_hash) else {
                return VerifyOutcome {
                    valid: false,
                    needs_rehash: false,
                };
            };
            let argon2 = Argon2::default();
            let valid = argon2.verify_password(password.as_bytes(), &parsed).is_ok();
            let needs_rehash = valid && argon2_params_below_min(&parsed, cfg);
            VerifyOutcome {
                valid,
                needs_rehash,
            }
        }
        PasswordScheme::SmfBcrypt => {
            // SMF 2.1 hashes `lowercase_utf8(username) + raw_password` via PHP `password_hash(..., PASSWORD_BCRYPT)`
            // (which truncates inputs at 72 bytes). Also accept raw-password `$2y$` hashes imported from
            // phpBB 3.x / XenForo 2.x.
            let mut smf_input = Zeroizing::new(Vec::with_capacity(username.len() + password.len()));
            smf_input.extend_from_slice(username.to_lowercase().as_bytes());
            smf_input.extend_from_slice(password.as_bytes());
            let smf_slice = &smf_input[..smf_input.len().min(72)];
            let pw_bytes = password.as_bytes();
            let raw_slice = &pw_bytes[..pw_bytes.len().min(72)];

            let valid = bcrypt::verify(smf_slice, stored_hash).unwrap_or(false)
                || bcrypt::verify(raw_slice, stored_hash).unwrap_or(false);
            VerifyOutcome {
                valid,
                needs_rehash: valid,
            }
        }
        PasswordScheme::SmfSha1 => {
            // Legacy SMF 2.0 format: sha1(lowercase_utf8(username) + raw_password)
            let mut hasher = Sha1::new();
            hasher.update(username.to_lowercase().as_bytes());
            hasher.update(password.as_bytes());
            let computed = hex::encode(hasher.finalize());
            let stored_lower = stored_hash.trim().to_ascii_lowercase();
            let valid = stored_lower.len() == 40
                && bool::from(computed.as_bytes().ct_eq(stored_lower.as_bytes()));
            VerifyOutcome {
                valid,
                needs_rehash: valid,
            }
        }
    }
}

fn argon2_params_below_min(parsed: &PasswordHash<'_>, min_cfg: Argon2Config) -> bool {
    let Ok(params) = Params::try_from(parsed) else {
        return true;
    };
    params.m_cost() < min_cfg.memory_kib
        || params.t_cost() < min_cfg.iterations
        || params.p_cost() < min_cfg.parallelism
}
