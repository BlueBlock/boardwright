//! Pure-Rust W3C WebAuthn Level 2/3 Relying Party verifier (`ciborium` + `ring`, zero OpenSSL).
//!
//! Supports passkeys and hardware security keys using:
//! - **ES256** (`COSE alg -7`, P-256 + SHA-256)
//! - **ES384** (`COSE alg -35`, P-384 + SHA-384)
//! - **RS256** (`COSE alg -257`, RSASSA-PKCS1-v1_5 + SHA-256)

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64_URL;
use ciborium::Value as CborValue;
use rand::RngCore;
use rand::rngs::OsRng;
use ring::signature::{
    ECDSA_P256_SHA256_ASN1, ECDSA_P384_SHA384_ASN1, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey,
};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use thiserror::Error;

pub const COSE_ALG_ES256: i32 = -7;
pub const COSE_ALG_ES384: i32 = -35;
pub const COSE_ALG_RS256: i32 = -257;

#[derive(Debug, Error)]
pub enum WebAuthnError {
    #[error("invalid WebAuthn payload: {0}")]
    InvalidPayload(String),
    #[error("WebAuthn challenge mismatch")]
    ChallengeMismatch,
    #[error("WebAuthn origin mismatch")]
    OriginMismatch,
    #[error("WebAuthn RP ID hash mismatch")]
    RpIdMismatch,
    #[error("user presence flag not set by authenticator")]
    UserNotPresent,
    #[error("unsupported COSE public key algorithm {0}")]
    UnsupportedAlgorithm(i32),
    #[error("authenticator signature verification failed")]
    SignatureInvalid,
    #[error("authenticator sign counter regression detected (possible cloned key)")]
    SignCountRollback,
}

#[derive(Debug, Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
}

#[derive(Debug, Clone)]
pub struct VerifiedRegistration {
    pub credential_id: Vec<u8>,
    pub public_key_cose: Vec<u8>,
    pub algorithm: i32,
    pub sign_count: u32,
}

#[derive(Debug, Clone)]
pub struct VerifiedAuthentication {
    pub new_sign_count: u32,
}

/// Generates a fresh 32-byte cryptographically random WebAuthn challenge and its SHA-256 hash.
#[must_use]
pub fn generate_challenge() -> ([u8; 32], Vec<u8>) {
    let mut raw = [0u8; 32];
    OsRng.fill_bytes(&mut raw);
    let hash = Sha256::digest(raw).to_vec();
    (raw, hash)
}

/// Encodes binary WebAuthn fields (challenge, credential IDs) as unpadded base64url.
#[must_use]
pub fn b64url_encode(bytes: &[u8]) -> String {
    B64_URL.encode(bytes)
}

/// Decodes unpadded (or padded) base64url strings from browser WebAuthn APIs.
pub fn b64url_decode(raw: &str) -> Result<Vec<u8>, WebAuthnError> {
    let clean = raw.trim().trim_end_matches('=');
    B64_URL
        .decode(clean)
        .map_err(|e| WebAuthnError::InvalidPayload(format!("invalid base64url: {e}")))
}

/// Extracts `(rp_id, origin)` from the configured public URL (e.g. `https://forum.example.com`).
pub fn rp_and_origin_from_public_url(public_url: &str) -> Result<(String, String), WebAuthnError> {
    let parsed = url::Url::parse(public_url.trim())
        .map_err(|e| WebAuthnError::InvalidPayload(format!("invalid public_url: {e}")))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| WebAuthnError::InvalidPayload("public_url missing host".to_string()))?
        .to_ascii_lowercase();
    let origin = parsed.origin().ascii_serialization();
    Ok((host, origin))
}

fn verify_client_data(
    client_data_json: &[u8],
    expected_type: &str,
    expected_challenge: &[u8],
    expected_origin: &str,
) -> Result<(), WebAuthnError> {
    let cd: ClientData = serde_json::from_slice(client_data_json)
        .map_err(|e| WebAuthnError::InvalidPayload(format!("clientDataJSON parse error: {e}")))?;
    if cd.kind != expected_type {
        return Err(WebAuthnError::InvalidPayload(format!(
            "unexpected clientData type '{}'",
            cd.kind
        )));
    }
    let got_challenge = b64url_decode(&cd.challenge)?;
    if !bool::from(got_challenge.as_slice().ct_eq(expected_challenge)) {
        return Err(WebAuthnError::ChallengeMismatch);
    }
    if cd.origin.trim_end_matches('/') != expected_origin.trim_end_matches('/') {
        return Err(WebAuthnError::OriginMismatch);
    }
    Ok(())
}

/// Verifies a browser `navigator.credentials.create(...)` registration response and extracts
/// the attested credential ID and COSE public key.
pub fn verify_registration(
    client_data_json: &[u8],
    attestation_object: &[u8],
    expected_challenge: &[u8],
    expected_rp_id: &str,
    expected_origin: &str,
) -> Result<VerifiedRegistration, WebAuthnError> {
    verify_client_data(
        client_data_json,
        "webauthn.create",
        expected_challenge,
        expected_origin,
    )?;

    let att_val: CborValue = ciborium::from_reader(attestation_object)
        .map_err(|e| WebAuthnError::InvalidPayload(format!("attestationObject CBOR error: {e}")))?;
    let att_map = att_val
        .as_map()
        .ok_or_else(|| WebAuthnError::InvalidPayload("attestationObject not a map".to_string()))?;

    let auth_data = att_map
        .iter()
        .find_map(|(k, v)| {
            (k.as_text() == Some("authData"))
                .then(|| v.as_bytes())
                .flatten()
        })
        .ok_or_else(|| WebAuthnError::InvalidPayload("missing authData".to_string()))?;

    if auth_data.len() < 55 {
        return Err(WebAuthnError::InvalidPayload(
            "authData too short for attested credential".to_string(),
        ));
    }

    let expected_rp_hash = Sha256::digest(expected_rp_id.as_bytes());
    if !bool::from(auth_data[0..32].ct_eq(expected_rp_hash.as_slice())) {
        return Err(WebAuthnError::RpIdMismatch);
    }
    let flags = auth_data[32];
    if (flags & 0x01) == 0 {
        return Err(WebAuthnError::UserNotPresent);
    }
    if (flags & 0x40) == 0 {
        return Err(WebAuthnError::InvalidPayload(
            "AT (attested credential data) flag missing".to_string(),
        ));
    }

    let sign_count =
        u32::from_be_bytes([auth_data[33], auth_data[34], auth_data[35], auth_data[36]]);
    let cred_id_len = usize::from(u16::from_be_bytes([auth_data[53], auth_data[54]]));
    let cred_end = 55usize.checked_add(cred_id_len).ok_or_else(|| {
        WebAuthnError::InvalidPayload("credential ID length overflow".to_string())
    })?;
    if cred_id_len == 0 || cred_end >= auth_data.len() {
        return Err(WebAuthnError::InvalidPayload(
            "invalid credential ID bounds in authData".to_string(),
        ));
    }

    let credential_id = auth_data[55..cred_end].to_vec();
    let cose_slice = &auth_data[cred_end..];
    let mut cursor = std::io::Cursor::new(cose_slice);
    let cose_val: CborValue = ciborium::from_reader(&mut cursor)
        .map_err(|e| WebAuthnError::InvalidPayload(format!("COSE public key CBOR error: {e}")))?;
    let cose_len = usize::try_from(cursor.position()).unwrap_or(cose_slice.len());
    let public_key_cose = cose_slice[..cose_len].to_vec();

    // Validate COSE key structure and algorithm upfront.
    let (alg, _verifier_bytes) = decode_cose_public_key(&cose_val)?;

    Ok(VerifiedRegistration {
        credential_id,
        public_key_cose,
        algorithm: alg,
        sign_count,
    })
}

/// Verifies a browser `navigator.credentials.get(...)` authentication assertion against a stored
/// COSE public key and enforces monotonic sign-counter replay/clone protection.
#[allow(clippy::too_many_arguments)]
pub fn verify_authentication(
    client_data_json: &[u8],
    authenticator_data: &[u8],
    signature: &[u8],
    stored_public_key_cose: &[u8],
    stored_sign_count: u32,
    expected_challenge: &[u8],
    expected_rp_id: &str,
    expected_origin: &str,
) -> Result<VerifiedAuthentication, WebAuthnError> {
    verify_client_data(
        client_data_json,
        "webauthn.get",
        expected_challenge,
        expected_origin,
    )?;

    if authenticator_data.len() < 37 {
        return Err(WebAuthnError::InvalidPayload(
            "authenticatorData too short".to_string(),
        ));
    }
    let expected_rp_hash = Sha256::digest(expected_rp_id.as_bytes());
    if !bool::from(authenticator_data[0..32].ct_eq(expected_rp_hash.as_slice())) {
        return Err(WebAuthnError::RpIdMismatch);
    }
    let flags = authenticator_data[32];
    if (flags & 0x01) == 0 {
        return Err(WebAuthnError::UserNotPresent);
    }

    let new_sign_count = u32::from_be_bytes([
        authenticator_data[33],
        authenticator_data[34],
        authenticator_data[35],
        authenticator_data[36],
    ]);

    let cose_val: CborValue = ciborium::from_reader(stored_public_key_cose)
        .map_err(|e| WebAuthnError::InvalidPayload(format!("stored COSE key corrupt: {e}")))?;
    let (alg, key_bytes) = decode_cose_public_key(&cose_val)?;

    let client_data_hash = Sha256::digest(client_data_json);
    let mut signed_msg = Vec::with_capacity(authenticator_data.len() + 32);
    signed_msg.extend_from_slice(authenticator_data);
    signed_msg.extend_from_slice(&client_data_hash);

    let ring_alg: &dyn ring::signature::VerificationAlgorithm = match alg {
        COSE_ALG_ES256 => &ECDSA_P256_SHA256_ASN1,
        COSE_ALG_ES384 => &ECDSA_P384_SHA384_ASN1,
        COSE_ALG_RS256 => &RSA_PKCS1_2048_8192_SHA256,
        other => return Err(WebAuthnError::UnsupportedAlgorithm(other)),
    };

    UnparsedPublicKey::new(ring_alg, &key_bytes)
        .verify(&signed_msg, signature)
        .map_err(|_| WebAuthnError::SignatureInvalid)?;

    // W3C WebAuthn spec: if either stored or new sign_count is non-zero, new MUST be > stored.
    if (new_sign_count > 0 || stored_sign_count > 0) && new_sign_count <= stored_sign_count {
        return Err(WebAuthnError::SignCountRollback);
    }

    Ok(VerifiedAuthentication { new_sign_count })
}

fn cbor_map_get_int(map: &[(CborValue, CborValue)], key: i128) -> Option<&CborValue> {
    map.iter()
        .find_map(|(k, v)| (k.as_integer().map(i128::from) == Some(key)).then_some(v))
}

fn decode_cose_public_key(cose: &CborValue) -> Result<(i32, Vec<u8>), WebAuthnError> {
    let map = cose
        .as_map()
        .ok_or_else(|| WebAuthnError::InvalidPayload("COSE key is not a CBOR map".to_string()))?;

    let kty = cbor_map_get_int(map, 1)
        .and_then(CborValue::as_integer)
        .map(i128::from)
        .ok_or_else(|| WebAuthnError::InvalidPayload("COSE key missing kty".to_string()))?;
    let alg_i128 = cbor_map_get_int(map, 3)
        .and_then(CborValue::as_integer)
        .map(i128::from)
        .ok_or_else(|| WebAuthnError::InvalidPayload("COSE key missing alg".to_string()))?;
    let alg = i32::try_from(alg_i128)
        .map_err(|_| WebAuthnError::InvalidPayload("COSE alg out of range".to_string()))?;

    match (kty, alg) {
        (2, COSE_ALG_ES256) => {
            let crv = cbor_map_get_int(map, -1)
                .and_then(CborValue::as_integer)
                .map(i128::from);
            if crv != Some(1) {
                return Err(WebAuthnError::InvalidPayload(
                    "ES256 key must use P-256 curve (crv=1)".to_string(),
                ));
            }
            let x = cbor_map_get_int(map, -2)
                .and_then(CborValue::as_bytes)
                .ok_or_else(|| WebAuthnError::InvalidPayload("missing EC x coord".to_string()))?;
            let y = cbor_map_get_int(map, -3)
                .and_then(CborValue::as_bytes)
                .ok_or_else(|| WebAuthnError::InvalidPayload("missing EC y coord".to_string()))?;
            if x.len() != 32 || y.len() != 32 {
                return Err(WebAuthnError::InvalidPayload(
                    "P-256 coordinates must be 32 bytes each".to_string(),
                ));
            }
            let mut sec1 = Vec::with_capacity(65);
            sec1.push(0x04);
            sec1.extend_from_slice(x);
            sec1.extend_from_slice(y);
            Ok((COSE_ALG_ES256, sec1))
        }
        (2, COSE_ALG_ES384) => {
            let crv = cbor_map_get_int(map, -1)
                .and_then(CborValue::as_integer)
                .map(i128::from);
            if crv != Some(2) {
                return Err(WebAuthnError::InvalidPayload(
                    "ES384 key must use P-384 curve (crv=2)".to_string(),
                ));
            }
            let x = cbor_map_get_int(map, -2)
                .and_then(CborValue::as_bytes)
                .ok_or_else(|| WebAuthnError::InvalidPayload("missing EC x coord".to_string()))?;
            let y = cbor_map_get_int(map, -3)
                .and_then(CborValue::as_bytes)
                .ok_or_else(|| WebAuthnError::InvalidPayload("missing EC y coord".to_string()))?;
            if x.len() != 48 || y.len() != 48 {
                return Err(WebAuthnError::InvalidPayload(
                    "P-384 coordinates must be 48 bytes each".to_string(),
                ));
            }
            let mut sec1 = Vec::with_capacity(97);
            sec1.push(0x04);
            sec1.extend_from_slice(x);
            sec1.extend_from_slice(y);
            Ok((COSE_ALG_ES384, sec1))
        }
        (3, COSE_ALG_RS256) => {
            let n = cbor_map_get_int(map, -1)
                .and_then(CborValue::as_bytes)
                .ok_or_else(|| WebAuthnError::InvalidPayload("missing RSA modulus".to_string()))?;
            let e = cbor_map_get_int(map, -2)
                .and_then(CborValue::as_bytes)
                .ok_or_else(|| WebAuthnError::InvalidPayload("missing RSA exponent".to_string()))?;
            if n.len() < 256 || e.is_empty() {
                return Err(WebAuthnError::InvalidPayload(
                    "RSA key must be at least 2048 bits".to_string(),
                ));
            }
            Ok((COSE_ALG_RS256, encode_der_rsa_public_key(n, e)))
        }
        _ => Err(WebAuthnError::UnsupportedAlgorithm(alg)),
    }
}

fn encode_der_len(len: usize, out: &mut Vec<u8>) {
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xFF {
        out.push(0x81);
        out.push(len as u8);
    } else {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xFF) as u8);
    }
}

fn encode_der_positive_integer(raw: &[u8]) -> Vec<u8> {
    let trimmed = match raw.iter().position(|&b| b != 0) {
        Some(idx) => &raw[idx..],
        None => &[0u8],
    };
    let needs_leading_zero = (trimmed[0] & 0x80) != 0;
    let body_len = trimmed.len() + usize::from(needs_leading_zero);
    let mut out = Vec::with_capacity(4 + body_len);
    out.push(0x02);
    encode_der_len(body_len, &mut out);
    if needs_leading_zero {
        out.push(0x00);
    }
    out.extend_from_slice(trimmed);
    out
}

fn encode_der_rsa_public_key(n: &[u8], e: &[u8]) -> Vec<u8> {
    let n_der = encode_der_positive_integer(n);
    let e_der = encode_der_positive_integer(e);
    let seq_len = n_der.len() + e_der.len();
    let mut out = Vec::with_capacity(4 + seq_len);
    out.push(0x30);
    encode_der_len(seq_len, &mut out);
    out.extend_from_slice(&n_der);
    out.extend_from_slice(&e_der);
    out
}
