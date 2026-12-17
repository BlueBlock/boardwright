//! Post-quantum signed Community Center static plugin registry (`index.json` envelope).
//!
//! Enables zero-centralized-lock-in plugin catalogs hosted on any static HTTPS/S3/GitHub Pages
//! endpoint, signed with FIPS 204 **ML-DSA-87** (lattice) and/or FIPS 205
//! **SLH-DSA-SHAKE-256f** (hash-based) signatures and pinning both SHA-512 and SHA-256
//! digests for every `.bwp` package.

use std::io::Read as _;
use std::path::Path;

use bw_core::plugin::PluginError;
use chrono::Utc;
use fips204::ml_dsa_87;
use fips204::traits::{
    SerDes as Fips204SerDes, Signer as Fips204Signer, Verifier as Fips204Verifier,
};
use fips205::slh_dsa_shake_256f;
use fips205::traits::{
    SerDes as Fips205SerDes, Signer as Fips205Signer, Verifier as Fips205Verifier,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256, Sha512};
use zip::ZipArchive;

use crate::wasm::{
    PluginManifest, SignaturePolicy, VerifiedBwpBundle, install_bwp_bundle_with_policy,
    validate_plugin_manifest,
};

pub const REGISTRY_SIGNATURE_CONTEXT: &[u8] = b"boardwright-registry-v2";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryPluginEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub api_compat: String,
    pub capabilities: Vec<String>,
    pub http_allowlist: Vec<String>,
    pub download_url: String,
    pub bwp_sha512: String,
    pub bwp_sha256: String,
    pub wasm_sha256: String,
    pub signature_schemes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryIndex {
    pub schema_version: u32,
    pub registry_name: String,
    pub generated_at: String,
    pub plugins: Vec<RegistryPluginEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistrySignatureEntry {
    pub algorithm: String,
    pub signature_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryEnvelope {
    pub schema_version: u32,
    pub index_json: String,
    pub signatures: Vec<RegistrySignatureEntry>,
}

#[derive(Debug, Clone)]
pub struct VerifiedRegistry {
    pub index: RegistryIndex,
    pub verified_algorithms: Vec<String>,
}

/// Scans `bwp_dir` for `.bwp` bundles, hashes each bundle (`SHA-512` + `SHA-256` + `wasm_sha256`),
/// builds a deterministic `RegistryIndex`, and signs it with ML-DSA-87 and/or SLH-DSA-SHAKE-256f.
pub fn build_signed_registry_index(
    bwp_dir: &Path,
    base_url: &str,
    registry_name: &str,
    mldsa87_sk_hex: Option<&str>,
    slhdsa256f_sk_hex: Option<&str>,
) -> Result<RegistryEnvelope, PluginError> {
    if mldsa87_sk_hex.is_none() && slhdsa256f_sk_hex.is_none() {
        return Err(PluginError::Init(
            "at least one PQ signing key (ML-DSA-87 or SLH-DSA-SHAKE-256f) is required to sign a registry index"
                .to_string(),
        ));
    }

    let mut entries = Vec::new();
    let rd = std::fs::read_dir(bwp_dir)
        .map_err(|e| PluginError::Init(format!("read bwp_dir '{}': {e}", bwp_dir.display())))?;
    let mut bwp_paths = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("bwp") {
            bwp_paths.push(p);
        }
    }
    bwp_paths.sort();

    let clean_base = base_url.trim_end_matches('/');
    for path in bwp_paths {
        let raw = std::fs::read(&path)
            .map_err(|e| PluginError::Init(format!("read '{}': {e}", path.display())))?;
        let bwp_sha512 = hex::encode(Sha512::digest(&raw));
        let bwp_sha256 = hex::encode(Sha256::digest(&raw));

        let mut archive = ZipArchive::new(std::io::Cursor::new(&raw))
            .map_err(|e| PluginError::Init(format!("open zip '{}': {e}", path.display())))?;

        let mut manifest_bytes = Vec::new();
        let mut wasm_bytes = Vec::new();
        let mut schemes = Vec::new();

        for i in 0..archive.len() {
            let mut f = archive
                .by_index(i)
                .map_err(|e| PluginError::Init(e.to_string()))?;
            let name = f
                .name()
                .map_err(|e| PluginError::Init(e.to_string()))?
                .replace('\\', "/");
            if name == "plugin.toml" {
                f.read_to_end(&mut manifest_bytes)
                    .map_err(|e| PluginError::Init(e.to_string()))?;
            } else if name == "plugin.wasm" {
                f.read_to_end(&mut wasm_bytes)
                    .map_err(|e| PluginError::Init(e.to_string()))?;
            } else if name == "SIGNATURE.mldsa87" {
                schemes.push("ml-dsa-87".to_string());
            } else if name == "SIGNATURE.slhdsa256f" {
                schemes.push("slh-dsa-shake-256f".to_string());
            }
        }
        schemes.sort();

        let manifest_str = std::str::from_utf8(&manifest_bytes)
            .map_err(|_| PluginError::Init("plugin.toml is not valid UTF-8".to_string()))?;
        let manifest: PluginManifest = toml::from_str(manifest_str)
            .map_err(|e| PluginError::Init(format!("invalid plugin.toml: {e}")))?;
        validate_plugin_manifest(&manifest)?;
        if wasm_bytes.is_empty() {
            return Err(PluginError::Init(format!(
                "bundle '{}' missing plugin.wasm",
                path.display()
            )));
        }
        let wasm_sha256 = hex::encode(Sha256::digest(&wasm_bytes));
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("plugin.bwp");
        let download_url = if clean_base.is_empty() {
            fname.to_string()
        } else {
            format!("{clean_base}/{fname}")
        };

        entries.push(RegistryPluginEntry {
            id: manifest.id,
            name: manifest.name,
            version: manifest.version,
            author: manifest.author,
            description: manifest.description,
            api_compat: manifest.api_compat,
            capabilities: manifest.capabilities,
            http_allowlist: manifest.http_allowlist,
            download_url,
            bwp_sha512,
            bwp_sha256,
            wasm_sha256,
            signature_schemes: schemes,
        });
    }

    let index = RegistryIndex {
        schema_version: 2,
        registry_name: registry_name.trim().to_string(),
        generated_at: Utc::now().to_rfc3339(),
        plugins: entries,
    };
    let index_json = serde_json::to_string_pretty(&index)
        .map_err(|e| PluginError::Init(format!("serialize index: {e}")))?;

    let mut signatures = Vec::new();
    if let Some(sk_hex) = mldsa87_sk_hex {
        let sk_raw = decode_prefixed_hex(sk_hex, "mldsa87")?;
        let arr: [u8; ml_dsa_87::SK_LEN] = sk_raw.try_into().map_err(|_| {
            PluginError::Init(format!(
                "invalid ML-DSA-87 secret key length (expected {} bytes)",
                ml_dsa_87::SK_LEN
            ))
        })?;
        let sk = ml_dsa_87::PrivateKey::try_from_bytes(arr)
            .map_err(|e| PluginError::Init(format!("invalid ML-DSA-87 secret key: {e}")))?;
        let sig = sk
            .try_sign(index_json.as_bytes(), REGISTRY_SIGNATURE_CONTEXT)
            .map_err(|e| PluginError::Init(format!("ML-DSA-87 sign failed: {e}")))?;
        signatures.push(RegistrySignatureEntry {
            algorithm: "ml-dsa-87".to_string(),
            signature_hex: hex::encode(sig),
        });
    }

    if let Some(sk_hex) = slhdsa256f_sk_hex {
        let sk_raw = decode_prefixed_hex(sk_hex, "slhdsa256f")?;
        let arr: [u8; slh_dsa_shake_256f::SK_LEN] = sk_raw.try_into().map_err(|_| {
            PluginError::Init(format!(
                "invalid SLH-DSA-SHAKE-256f secret key length (expected {} bytes)",
                slh_dsa_shake_256f::SK_LEN
            ))
        })?;
        let sk = slh_dsa_shake_256f::PrivateKey::try_from_bytes(arr).map_err(|e| {
            PluginError::Init(format!("invalid SLH-DSA-SHAKE-256f secret key: {e}"))
        })?;
        let sig = sk
            .try_sign(index_json.as_bytes(), REGISTRY_SIGNATURE_CONTEXT, true)
            .map_err(|e| PluginError::Init(format!("SLH-DSA-SHAKE-256f sign failed: {e}")))?;
        signatures.push(RegistrySignatureEntry {
            algorithm: "slh-dsa-shake-256f".to_string(),
            signature_hex: hex::encode(sig),
        });
    }

    Ok(RegistryEnvelope {
        schema_version: 2,
        index_json,
        signatures,
    })
}

/// Verifies a signed `RegistryEnvelope` JSON string against `trusted_keys` (`mldsa87:<hex>` and/or
/// `slhdsa256f:<hex>`) under the given `SignaturePolicy`.
pub fn verify_registry_envelope(
    envelope_json: &str,
    trusted_keys: &[String],
    policy: SignaturePolicy,
) -> Result<VerifiedRegistry, PluginError> {
    let envelope: RegistryEnvelope = serde_json::from_str(envelope_json)
        .map_err(|e| PluginError::Init(format!("invalid registry envelope JSON: {e}")))?;
    if envelope.schema_version != 2 {
        return Err(PluginError::Init(format!(
            "unsupported registry schema_version {}",
            envelope.schema_version
        )));
    }
    if envelope.signatures.is_empty() {
        return Err(PluginError::Init(
            "registry envelope contains no post-quantum signatures".to_string(),
        ));
    }

    let msg = envelope.index_json.as_bytes();
    let mut verified_algorithms = Vec::new();
    for sig_entry in &envelope.signatures {
        match sig_entry.algorithm.as_str() {
            "ml-dsa-87" => {
                let raw = hex::decode(sig_entry.signature_hex.trim())
                    .map_err(|e| PluginError::Init(format!("bad ML-DSA-87 sig hex: {e}")))?;
                let sig: [u8; ml_dsa_87::SIG_LEN] = raw.try_into().map_err(|_| {
                    PluginError::Init("invalid ML-DSA-87 signature length".to_string())
                })?;
                let ok = trusted_keys.iter().any(|k| {
                    decode_prefixed_hex(k, "mldsa87")
                        .ok()
                        .and_then(|b| <[u8; ml_dsa_87::PK_LEN]>::try_from(b).ok())
                        .and_then(|arr| ml_dsa_87::PublicKey::try_from_bytes(arr).ok())
                        .is_some_and(|pk| pk.verify(msg, &sig, REGISTRY_SIGNATURE_CONTEXT))
                });
                if !ok {
                    return Err(PluginError::Init(
                        "registry ML-DSA-87 signature did not verify under any trusted key"
                            .to_string(),
                    ));
                }
                verified_algorithms.push("ml-dsa-87".to_string());
            }
            "slh-dsa-shake-256f" => {
                let raw = hex::decode(sig_entry.signature_hex.trim())
                    .map_err(|e| PluginError::Init(format!("bad SLH-DSA-256f sig hex: {e}")))?;
                let sig: [u8; slh_dsa_shake_256f::SIG_LEN] = raw.try_into().map_err(|_| {
                    PluginError::Init("invalid SLH-DSA-SHAKE-256f signature length".to_string())
                })?;
                let ok = trusted_keys.iter().any(|k| {
                    decode_prefixed_hex(k, "slhdsa256f")
                        .ok()
                        .and_then(|b| <[u8; slh_dsa_shake_256f::PK_LEN]>::try_from(b).ok())
                        .and_then(|arr| slh_dsa_shake_256f::PublicKey::try_from_bytes(arr).ok())
                        .is_some_and(|pk| pk.verify(msg, &sig, REGISTRY_SIGNATURE_CONTEXT))
                });
                if !ok {
                    return Err(PluginError::Init(
                        "registry SLH-DSA-SHAKE-256f signature did not verify under any trusted key"
                            .to_string(),
                    ));
                }
                verified_algorithms.push("slh-dsa-shake-256f".to_string());
            }
            other => {
                return Err(PluginError::Init(format!(
                    "unsupported registry signature algorithm '{other}'"
                )));
            }
        }
    }

    if policy == SignaturePolicy::RequireDualPqc
        && (!verified_algorithms.iter().any(|a| a == "ml-dsa-87")
            || !verified_algorithms
                .iter()
                .any(|a| a == "slh-dsa-shake-256f"))
    {
        return Err(PluginError::Init(
            "RequireDualPqc policy requires BOTH ml-dsa-87 and slh-dsa-shake-256f registry signatures"
                .to_string(),
        ));
    }

    let index: RegistryIndex = serde_json::from_str(&envelope.index_json)
        .map_err(|e| PluginError::Init(format!("invalid registry index JSON: {e}")))?;
    Ok(VerifiedRegistry {
        index,
        verified_algorithms,
    })
}

/// Verifies `bwp_bytes` against the signed registry entry's `bwp_sha512` AND `bwp_sha256`
/// digests, then installs it safely into `plugins_dir` using `install_bwp_bundle_with_policy`.
pub fn verify_and_install_registry_bwp(
    entry: &RegistryPluginEntry,
    bwp_bytes: &[u8],
    plugins_dir: &Path,
    official_pubkey: Option<&str>,
    trusted_author_keys: &[String],
    allow_unsigned: bool,
    policy: SignaturePolicy,
) -> Result<VerifiedBwpBundle, PluginError> {
    let actual_sha512 = hex::encode(Sha512::digest(bwp_bytes));
    if !actual_sha512.eq_ignore_ascii_case(entry.bwp_sha512.trim()) {
        return Err(PluginError::Init(format!(
            "downloaded .bwp SHA-512 mismatch for '{}' (expected {}, got {actual_sha512})",
            entry.id, entry.bwp_sha512
        )));
    }
    let actual_sha256 = hex::encode(Sha256::digest(bwp_bytes));
    if !actual_sha256.eq_ignore_ascii_case(entry.bwp_sha256.trim()) {
        return Err(PluginError::Init(format!(
            "downloaded .bwp SHA-256 mismatch for '{}' (expected {}, got {actual_sha256})",
            entry.id, entry.bwp_sha256
        )));
    }

    std::fs::create_dir_all(plugins_dir)
        .map_err(|e| PluginError::Init(format!("create plugins_dir: {e}")))?;
    let staging = plugins_dir.join(format!(".staging-{}.bwp", entry.id));
    std::fs::write(&staging, bwp_bytes)
        .map_err(|e| PluginError::Init(format!("write staging bwp: {e}")))?;

    let result = install_bwp_bundle_with_policy(
        &staging,
        plugins_dir,
        official_pubkey,
        trusted_author_keys,
        allow_unsigned,
        policy,
    );
    let _ = std::fs::remove_file(&staging);
    let installed = result?;
    if installed.manifest.id != entry.id {
        return Err(PluginError::Init(format!(
            "registry entry id '{}' does not match bundle manifest id '{}'",
            entry.id, installed.manifest.id
        )));
    }
    Ok(installed)
}

fn decode_prefixed_hex(spec: &str, expected_alg: &str) -> Result<Vec<u8>, PluginError> {
    let trimmed = spec.trim();
    let hex_part = match trimmed.split_once(':') {
        Some((alg, rest)) if alg.eq_ignore_ascii_case(expected_alg) => rest.trim(),
        Some((alg, _)) => {
            return Err(PluginError::Init(format!(
                "key prefix '{alg}' does not match '{expected_alg}'"
            )));
        }
        None => trimmed,
    };
    hex::decode(hex_part).map_err(|e| PluginError::Init(format!("invalid key hex: {e}")))
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;
    use crate::wasm::{
        generate_mldsa87_keypair, generate_slhdsa256f_keypair, mldsa87_private_key_hex,
        mldsa87_public_key_hex, sign_manifest_mldsa87, sign_manifest_slhdsa256f,
        slhdsa256f_private_key_hex, slhdsa256f_public_key_hex,
    };

    #[test]
    fn dual_pqc_signed_registry_builds_verifies_and_installs() {
        let tmp = tempfile::tempdir().expect("tmp");
        let bwp_dir = tmp.path().join("bundles");
        let plugins_dir = tmp.path().join("plugins");
        std::fs::create_dir_all(&bwp_dir).expect("mkdir");

        let (ml_pk, ml_sk) = generate_mldsa87_keypair().expect("mldsa keygen");
        let (slh_pk, slh_sk) = generate_slhdsa256f_keypair().expect("slhdsa keygen");
        let ml_pk_spec = mldsa87_public_key_hex(&ml_pk);
        let slh_pk_spec = slhdsa256f_public_key_hex(&slh_pk);
        let ml_sk_hex = mldsa87_private_key_hex(&ml_sk);
        let slh_sk_hex = slhdsa256f_private_key_hex(&slh_sk);

        let manifest_toml = r#"
id = "hello_reg"
name = "Hello Registry"
version = "1.0.0"
author = "Boardwright Test"
description = "Test registry plugin"
api_compat = "1"
capabilities = ["ui.slot"]
"#;
        let wasm_bytes = wat::parse_str("(module)").expect("wat");
        let manifest_sha256 = format!(
            "{}  plugin.toml\n{}  plugin.wasm\n",
            hex::encode(Sha256::digest(manifest_toml.as_bytes())),
            hex::encode(Sha256::digest(&wasm_bytes)),
        );
        let bwp_ml_sig = sign_manifest_mldsa87(&ml_sk, &manifest_sha256).expect("sign ml");
        let bwp_slh_sig = sign_manifest_slhdsa256f(&slh_sk, &manifest_sha256).expect("sign slh");

        let bwp_path = bwp_dir.join("hello_reg.bwp");
        let mut zbuf = std::io::Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut zbuf);
            let opts = SimpleFileOptions::default();
            zw.start_file("plugin.toml", opts).expect("f1");
            zw.write_all(manifest_toml.as_bytes()).expect("w1");
            zw.start_file("plugin.wasm", opts).expect("f2");
            zw.write_all(&wasm_bytes).expect("w2");
            zw.start_file("MANIFEST.sha256", opts).expect("fm");
            zw.write_all(manifest_sha256.as_bytes()).expect("wm");
            zw.start_file("SIGNATURE.mldsa87", opts).expect("f3");
            zw.write_all(bwp_ml_sig.as_bytes()).expect("w3");
            zw.start_file("SIGNATURE.slhdsa256f", opts).expect("f4");
            zw.write_all(bwp_slh_sig.as_bytes()).expect("w4");
            zw.finish().expect("fin");
        }
        let bwp_raw = zbuf.into_inner();
        std::fs::write(&bwp_path, &bwp_raw).expect("write bwp");

        let env = build_signed_registry_index(
            &bwp_dir,
            "https://plugins.example.com/v2",
            "Boardwright Official Test Registry",
            Some(&ml_sk_hex),
            Some(&slh_sk_hex),
        )
        .expect("build registry");
        let env_json = serde_json::to_string_pretty(&env).expect("json");

        let trusted = vec![ml_pk_spec.clone(), slh_pk_spec.clone()];
        let verified =
            verify_registry_envelope(&env_json, &trusted, SignaturePolicy::RequireDualPqc)
                .expect("verify dual pqc");
        assert_eq!(verified.index.plugins.len(), 1);
        assert_eq!(verified.verified_algorithms.len(), 2);

        // Tampered envelope must fail verification
        let tampered = env_json.replace("Hello Registry", "Evil Registry");
        assert!(verify_registry_envelope(&tampered, &trusted, SignaturePolicy::AnyPqc).is_err());

        // Tampered .bwp bytes must fail SHA-512 check
        let mut bad_bwp = bwp_raw.clone();
        bad_bwp.push(0xFF);
        assert!(
            verify_and_install_registry_bwp(
                &verified.index.plugins[0],
                &bad_bwp,
                &plugins_dir,
                None,
                &trusted,
                false,
                SignaturePolicy::RequireDualPqc,
            )
            .is_err()
        );

        // Clean .bwp verifies & installs
        let installed = verify_and_install_registry_bwp(
            &verified.index.plugins[0],
            &bwp_raw,
            &plugins_dir,
            None,
            &trusted,
            false,
            SignaturePolicy::RequireDualPqc,
        )
        .expect("install from registry");
        assert_eq!(installed.manifest.id, "hello_reg");
        assert!(plugins_dir.join("hello_reg").join("plugin.wasm").exists());
    }
}
