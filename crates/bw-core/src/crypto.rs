//! Crypto-agile secret-at-rest encryption with multi-key rotation and
//! layered dual-family AEAD cascade (`v2:` = `XChaCha20-Poly1305` wrapping `AES-256-GCM`).
//!
//! Wire formats:
//! - `v1:` (legacy single-cipher): `b"v1:" || xnonce (24B) || XChaCha20-Poly1305(key, xnonce, pt, aad)`
//! - `v2:` (default dual-cipher cascade):
//!   `b"v2:" || aes_nonce (12B) || xnonce (24B) || XChaCha20-Poly1305(k_outer, xnonce, AES-256-GCM(k_inner, aes_nonce, pt, aad), aad || b"|v2|" || aes_nonce)`
//!   where `k_inner` and `k_outer` are independent 256-bit keys derived via `HKDF-SHA512`.

use aes_gcm::{Aes256Gcm, Nonce as AesNonce};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use rand::RngCore;
use rand::rngs::OsRng;
use sha2::Sha512;
use thiserror::Error;
use zeroize::Zeroizing;

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("invalid secret key specification: {0}")]
    InvalidKey(String),
    #[error("secret encryption failed")]
    EncryptionFailed,
    #[error("secret decryption failed")]
    DecryptionFailed,
}

/// Active encryption suite used for newly written secret blobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SecretCipherSuite {
    /// Legacy single-cipher `v1:` (`XChaCha20-Poly1305`).
    XChaCha20Poly1305V1,
    /// Layered dual-family `v2:` (`XChaCha20-Poly1305` wrapping `AES-256-GCM` with HKDF-SHA512 subkeys).
    #[default]
    CascadeAes256GcmXChaCha20V2,
}

impl SecretCipherSuite {
    /// Parses configuration names (`cascade_v2`, `xchacha20_v1`).
    pub fn from_config_str(raw: &str) -> Result<Self, CryptoError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "cascade_v2" | "v2" | "dual" => Ok(Self::CascadeAes256GcmXChaCha20V2),
            "xchacha20_v1" | "v1" => Ok(Self::XChaCha20Poly1305V1),
            other => Err(CryptoError::InvalidKey(format!(
                "unsupported security.secret_cipher '{other}' (expected 'cascade_v2' or 'xchacha20_v1')"
            ))),
        }
    }

    #[must_use]
    pub fn wire_prefix(self) -> &'static [u8; 3] {
        match self {
            Self::XChaCha20Poly1305V1 => b"v1:",
            Self::CascadeAes256GcmXChaCha20V2 => b"v2:",
        }
    }
}

/// Parses a single versioned 32-byte key (`v1:<64-hex>` or `v2:<64-hex>` or `<id>:<64-hex>`).
pub fn parse_versioned_key(raw: &str) -> Result<[u8; 32], CryptoError> {
    let trimmed = raw.trim();
    let hex_part = match trimmed.split_once(':') {
        Some((prefix, rest))
            if !prefix.is_empty()
                && prefix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') =>
        {
            rest.trim()
        }
        _ => {
            return Err(CryptoError::InvalidKey(
                "key must use '<version>:<64-hex>' format (e.g. 'v2:<64-hex>')".to_string(),
            ));
        }
    };
    let bytes = hex::decode(hex_part)
        .map_err(|_| CryptoError::InvalidKey("key payload is not valid hex".to_string()))?;
    let arr: [u8; 32] = bytes.try_into().map_err(|_| {
        CryptoError::InvalidKey("key must decode to exactly 32 bytes (64 hex chars)".to_string())
    })?;
    Ok(arr)
}

/// Generates a fresh 32-byte random key formatted as `v2:<64-hex>`.
#[must_use]
pub fn generate_versioned_key_v2() -> String {
    let mut raw = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(raw.as_mut());
    format!("v2:{}", hex::encode(*raw))
}

/// Multi-key rotation ring supporting transparent decryption across keys and cipher versions.
#[derive(Clone)]
pub struct SecretKeyring {
    active: Zeroizing<[u8; 32]>,
    fallbacks: Vec<Zeroizing<[u8; 32]>>,
    suite: SecretCipherSuite,
}

impl std::fmt::Debug for SecretKeyring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretKeyring")
            .field("suite", &self.suite)
            .field("fallback_keys", &self.fallbacks.len())
            .finish()
    }
}

impl SecretKeyring {
    #[must_use]
    pub fn single(key: [u8; 32], suite: SecretCipherSuite) -> Self {
        Self {
            active: Zeroizing::new(key),
            fallbacks: Vec::new(),
            suite,
        }
    }

    #[must_use]
    pub fn with_fallbacks(
        active: [u8; 32],
        fallbacks: Vec<[u8; 32]>,
        suite: SecretCipherSuite,
    ) -> Self {
        Self {
            active: Zeroizing::new(active),
            fallbacks: fallbacks.into_iter().map(Zeroizing::new).collect(),
            suite,
        }
    }

    /// Parses a primary key string (which may itself be comma-separated `"v2:new,v1:old"`)
    /// plus optional `previous_keys` list into an ordered keyring.
    pub fn from_config(
        primary: &str,
        previous_keys: &[String],
        suite: SecretCipherSuite,
    ) -> Result<Self, CryptoError> {
        let mut parsed = Vec::new();
        for part in primary.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            parsed.push(parse_versioned_key(part)?);
        }
        for prev in previous_keys {
            for part in prev.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                parsed.push(parse_versioned_key(part)?);
            }
        }
        let mut iter = parsed.into_iter();
        let active = iter
            .next()
            .ok_or_else(|| CryptoError::InvalidKey("at least one key is required".to_string()))?;
        let fallbacks: Vec<[u8; 32]> = iter.collect();
        Ok(Self::with_fallbacks(active, fallbacks, suite))
    }

    #[must_use]
    pub fn active_key_bytes(&self) -> [u8; 32] {
        *self.active
    }

    /// Returns all key material in priority order (active key first, then fallback keys),
    /// wrapped in `Zeroizing` so callers can verify rotated MACs without leaking raw key copies.
    #[must_use]
    pub fn all_key_bytes(&self) -> Vec<Zeroizing<[u8; 32]>> {
        let mut keys = Vec::with_capacity(1 + self.fallbacks.len());
        keys.push(self.active.clone());
        keys.extend(self.fallbacks.iter().cloned());
        keys
    }

    #[must_use]
    pub fn suite(&self) -> SecretCipherSuite {
        self.suite
    }

    /// Encrypts `plaintext` with `aad` using the active key and configured cipher suite.
    pub fn encrypt(&self, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        match self.suite {
            SecretCipherSuite::XChaCha20Poly1305V1 => encrypt_v1(&self.active, aad, plaintext),
            SecretCipherSuite::CascadeAes256GcmXChaCha20V2 => {
                encrypt_v2_cascade(&self.active, aad, plaintext)
            }
        }
    }

    /// Decrypts `blob` trying the active key first, then every fallback key, across both `v2:`
    /// and `v1:` formats. Returns `(plaintext, needs_reencrypt)` where `needs_reencrypt` is true
    /// if the blob used an older cipher version or a non-active fallback key.
    pub fn decrypt_with_status(
        &self,
        aad: &[u8],
        blob: &[u8],
    ) -> Result<(Zeroizing<Vec<u8>>, bool), CryptoError> {
        let is_current_version = blob.starts_with(self.suite.wire_prefix());
        if let Ok(pt) = decrypt_any_version(&self.active, aad, blob) {
            return Ok((Zeroizing::new(pt), !is_current_version));
        }
        for fb in &self.fallbacks {
            if let Ok(pt) = decrypt_any_version(fb, aad, blob) {
                return Ok((Zeroizing::new(pt), true));
            }
        }
        Err(CryptoError::DecryptionFailed)
    }

    /// Decrypts `blob` returning only the plaintext bytes.
    pub fn decrypt(&self, aad: &[u8], blob: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let (pt, _) = self.decrypt_with_status(aad, blob)?;
        Ok(pt.to_vec())
    }
}

type CascadeSubkeys = (Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>);

fn derive_cascade_v2_subkeys(
    master_key: &[u8; 32],
    aad: &[u8],
) -> Result<CascadeSubkeys, CryptoError> {
    let hk = Hkdf::<Sha512>::new(Some(b"bw:secret-cascade:v2"), master_key);
    let mut inner_info = Vec::with_capacity(28 + aad.len());
    inner_info.extend_from_slice(b"bw:cascade:v2:aes256gcm:");
    inner_info.extend_from_slice(aad);

    let mut outer_info = Vec::with_capacity(36 + aad.len());
    outer_info.extend_from_slice(b"bw:cascade:v2:xchacha20poly1305:");
    outer_info.extend_from_slice(aad);

    let mut k_inner = Zeroizing::new([0u8; 32]);
    let mut k_outer = Zeroizing::new([0u8; 32]);
    hk.expand(&inner_info, k_inner.as_mut())
        .map_err(|_| CryptoError::EncryptionFailed)?;
    hk.expand(&outer_info, k_outer.as_mut())
        .map_err(|_| CryptoError::EncryptionFailed)?;
    Ok((k_inner, k_outer))
}

/// Encrypts using legacy `v1:` (`XChaCha20-Poly1305`).
pub fn encrypt_v1(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let cipher = XChaCha20Poly1305::new(key.into());
    let mut nonce_bytes = [0u8; 24];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = XNonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| CryptoError::EncryptionFailed)?;

    let mut out = Vec::with_capacity(3 + 24 + ciphertext.len());
    out.extend_from_slice(b"v1:");
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Encrypts using layered dual-family `v2:` (`XChaCha20-Poly1305` wrapping `AES-256-GCM`).
pub fn encrypt_v2_cascade(
    master_key: &[u8; 32],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let (k_inner, k_outer) = derive_cascade_v2_subkeys(master_key, aad)?;

    let mut aes_nonce_bytes = [0u8; 12];
    let mut xnonce_bytes = [0u8; 24];
    OsRng.fill_bytes(&mut aes_nonce_bytes);
    OsRng.fill_bytes(&mut xnonce_bytes);

    let inner_cipher = Aes256Gcm::new((&*k_inner).into());
    let inner_ct = inner_cipher
        .encrypt(
            AesNonce::from_slice(&aes_nonce_bytes),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| CryptoError::EncryptionFailed)?;

    let mut outer_aad = Vec::with_capacity(aad.len() + 4 + 12);
    outer_aad.extend_from_slice(aad);
    outer_aad.extend_from_slice(b"|v2|");
    outer_aad.extend_from_slice(&aes_nonce_bytes);

    let outer_cipher = XChaCha20Poly1305::new((&*k_outer).into());
    let outer_ct = outer_cipher
        .encrypt(
            XNonce::from_slice(&xnonce_bytes),
            Payload {
                msg: &inner_ct,
                aad: &outer_aad,
            },
        )
        .map_err(|_| CryptoError::EncryptionFailed)?;

    let mut out = Vec::with_capacity(3 + 12 + 24 + outer_ct.len());
    out.extend_from_slice(b"v2:");
    out.extend_from_slice(&aes_nonce_bytes);
    out.extend_from_slice(&xnonce_bytes);
    out.extend_from_slice(&outer_ct);
    Ok(out)
}

/// Decrypts either `v2:` Dual-AEAD Cascade or `v1:` XChaCha20-Poly1305 under `key`.
pub fn decrypt_any_version(
    key: &[u8; 32],
    aad: &[u8],
    blob: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if blob.starts_with(b"v2:") {
        if blob.len() < 3 + 12 + 24 + 16 + 16 {
            return Err(CryptoError::DecryptionFailed);
        }
        let aes_nonce_bytes = &blob[3..15];
        let xnonce_bytes = &blob[15..39];
        let outer_ct = &blob[39..];
        let (k_inner, k_outer) = derive_cascade_v2_subkeys(key, aad)?;

        let mut outer_aad = Vec::with_capacity(aad.len() + 4 + 12);
        outer_aad.extend_from_slice(aad);
        outer_aad.extend_from_slice(b"|v2|");
        outer_aad.extend_from_slice(aes_nonce_bytes);

        let outer_cipher = XChaCha20Poly1305::new((&*k_outer).into());
        let inner_ct = outer_cipher
            .decrypt(
                XNonce::from_slice(xnonce_bytes),
                Payload {
                    msg: outer_ct,
                    aad: &outer_aad,
                },
            )
            .map_err(|_| CryptoError::DecryptionFailed)?;

        let inner_cipher = Aes256Gcm::new((&*k_inner).into());
        inner_cipher
            .decrypt(
                AesNonce::from_slice(aes_nonce_bytes),
                Payload {
                    msg: &inner_ct,
                    aad,
                },
            )
            .map_err(|_| CryptoError::DecryptionFailed)
    } else if blob.starts_with(b"v1:") {
        if blob.len() < 3 + 24 + 16 {
            return Err(CryptoError::DecryptionFailed);
        }
        let nonce = XNonce::from_slice(&blob[3..27]);
        let ciphertext = &blob[27..];
        let cipher = XChaCha20Poly1305::new(key.into());
        cipher
            .decrypt(
                nonce,
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map_err(|_| CryptoError::DecryptionFailed)
    } else {
        Err(CryptoError::DecryptionFailed)
    }
}
