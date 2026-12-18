//! Sandboxed third-party WASM plugin runtime (`extism`), crypto-agile post-quantum `.bwp`
//! bundle verification (FIPS 204 ML-DSA-87 lattice + FIPS 205 SLH-DSA-SHAKE-256f hash-based),
//! tamper pinning, capability-escalation diffs, and circuit breaker.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bw_bbcode::sanitize::sanitize_html;
use bw_core::plugin::{
    BoardwrightPlugin, DomainEvent, ModerationDecision, PluginError, PluginMetadata,
    PluginPermissionDef, PostGuardInput, RegistrationGuardInput, SlotContext, UiSlot,
};
use bw_core::rbac::{PermissionEffect, PermissionScope};
use bw_db::plugins::{InstalledPluginRecord, InstalledPluginRepo};
use extism::{Manifest, Plugin, PluginBuilder, UserData, Val, ValType, Wasm};
use fips204::ml_dsa_87;
use fips204::traits::{
    SerDes as Fips204SerDes, Signer as Fips204Signer, Verifier as Fips204Verifier,
};
use fips205::slh_dsa_shake_256f;
use fips205::traits::{
    SerDes as Fips205SerDes, Signer as Fips205Signer, Verifier as Fips205Verifier,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use zip::ZipArchive;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustTier {
    VerifiedOfficial,
    AuthorSigned,
    UnsignedLocal,
}

impl TrustTier {
    #[must_use]
    pub fn db_source_kind(self) -> &'static str {
        match self {
            TrustTier::VerifiedOfficial => "wasm_verified",
            TrustTier::AuthorSigned => "wasm_author_signed",
            TrustTier::UnsignedLocal => "wasm_unsigned",
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            TrustTier::VerifiedOfficial => "Verified",
            TrustTier::AuthorSigned => "Author-Signed",
            TrustTier::UnsignedLocal => "Unverified (Unsigned)",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PluginPermissionManifest {
    pub key: String,
    #[serde(default = "default_board_scope")]
    pub scope: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub default_groups: Vec<String>,
}

fn default_board_scope() -> String {
    "board".to_string()
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PluginSettingSchemaEntry {
    pub key: String,
    #[serde(rename = "type", default = "default_string_type")]
    pub kind: String,
    #[serde(default)]
    pub default: serde_json::Value,
    #[serde(default)]
    pub label: String,
}

fn default_string_type() -> String {
    "string".to_string()
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    pub api_compat: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub http_allowlist: Vec<String>,
    #[serde(default)]
    pub permissions: Vec<PluginPermissionManifest>,
    #[serde(default)]
    pub settings_schema: Vec<PluginSettingSchemaEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CapabilityDiff {
    pub requires_reapproval: bool,
    pub added_capabilities: Vec<String>,
    pub added_http_hosts: Vec<String>,
}

#[must_use]
pub fn diff_capabilities(
    approved_caps: &[String],
    approved_http: &[String],
    new_caps: &[String],
    new_http: &[String],
) -> CapabilityDiff {
    let old_c: BTreeSet<&str> = approved_caps.iter().map(String::as_str).collect();
    let old_h: BTreeSet<&str> = approved_http.iter().map(String::as_str).collect();

    let added_capabilities: Vec<String> = new_caps
        .iter()
        .filter(|c| !old_c.contains(c.as_str()))
        .cloned()
        .collect();
    let added_http_hosts: Vec<String> = new_http
        .iter()
        .filter(|h| !old_h.contains(h.as_str()))
        .cloned()
        .collect();

    let requires_reapproval = !added_capabilities.is_empty() || !added_http_hosts.is_empty();
    CapabilityDiff {
        requires_reapproval,
        added_capabilities,
        added_http_hosts,
    }
}

#[derive(Debug, Clone)]
pub struct WasmLimitsConfig {
    pub max_memory_mib: u32,
    pub render_timeout_ms: u64,
    pub event_timeout_ms: u64,
    pub circuit_breaker_failures: u32,
    pub circuit_breaker_window_seconds: u64,
}

impl Default for WasmLimitsConfig {
    fn default() -> Self {
        Self {
            max_memory_mib: 16,
            render_timeout_ms: 50,
            event_timeout_ms: 2000,
            circuit_breaker_failures: 10,
            circuit_breaker_window_seconds: 60,
        }
    }
}

#[derive(Debug, Default)]
pub struct WasmCircuitBreaker {
    failures: Mutex<VecDeque<Instant>>,
    tripped: Mutex<bool>,
}

impl WasmCircuitBreaker {
    pub fn record_failure(&self, threshold: u32, window_secs: u64) -> bool {
        let now = Instant::now();
        let window = Duration::from_secs(window_secs.max(1));
        let mut q = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        while let Some(&front) = q.front() {
            if now.duration_since(front) > window {
                q.pop_front();
            } else {
                break;
            }
        }
        q.push_back(now);
        if u32::try_from(q.len()).unwrap_or(u32::MAX) >= threshold.max(1) {
            let mut tr = self.tripped.lock().unwrap_or_else(|p| p.into_inner());
            *tr = true;
            return true;
        }
        false
    }

    #[must_use]
    pub fn is_tripped(&self) -> bool {
        *self.tripped.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Domain-separation context string for FIPS 204 / FIPS 205 `.bwp` signatures.
pub const BWP_SIGNATURE_CONTEXT: &[u8] = b"boardwright-bwp-v1";

/// Lattice-based signature filename inside `.bwp` archives (NIST FIPS 204 ML-DSA-87, CNSA 2.0 Level 5).
pub const BWP_SIGNATURE_FILE: &str = "SIGNATURE.mldsa87";

/// Stateless hash-based signature filename inside `.bwp` archives (NIST FIPS 205 SLH-DSA-SHAKE-256f, Level 5).
pub const BWP_SLHDSA_SIGNATURE_FILE: &str = "SIGNATURE.slhdsa256f";

/// Post-quantum signature verification policy for `.bwp` bundles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SignaturePolicy {
    /// Accepts any valid post-quantum signature (`ML-DSA-87` or `SLH-DSA-SHAKE-256f`); if both
    /// signature files are present in the bundle, both must verify (prevents downgrade attacks).
    #[default]
    AnyPqc,
    /// Requires **both** independent post-quantum families (lattice `ML-DSA-87` AND hash-based
    /// `SLH-DSA-SHAKE-256f`) to verify before a bundle is trusted.
    RequireDualPqc,
}

impl SignaturePolicy {
    pub fn from_config_str(raw: &str) -> Result<Self, PluginError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "any_pqc" | "any" => Ok(Self::AnyPqc),
            "require_dual_pqc" | "dual" | "dual_pqc" => Ok(Self::RequireDualPqc),
            other => Err(PluginError::Init(format!(
                "invalid plugins.signature_policy '{other}' (expected 'any_pqc' or 'require_dual_pqc')"
            ))),
        }
    }
}

fn is_signature_or_manifest_file(rel: &str) -> bool {
    rel == "MANIFEST.sha256"
        || rel == BWP_SIGNATURE_FILE
        || rel == BWP_SLHDSA_SIGNATURE_FILE
        || rel == "SIGNATURE.ed25519"
}

/// Computes canonical `MANIFEST.sha256` text and aggregate 32-byte bundle SHA-256 across all
/// files in `dir` (excluding `MANIFEST.sha256` and signature files).
pub fn compute_dir_manifest_sha256(dir: &Path) -> Result<(String, Vec<u8>), PluginError> {
    let mut entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    collect_files_recursive(dir, dir, &mut entries)?;

    let mut manifest_txt = String::new();
    let mut agg_hasher = Sha256::new();
    for (rel, bytes) in entries {
        if is_signature_or_manifest_file(&rel) {
            continue;
        }
        let file_sha = hex::encode(Sha256::digest(&bytes));
        manifest_txt.push_str(&format!("{file_sha}  {rel}\n"));
        agg_hasher.update(rel.as_bytes());
        agg_hasher.update([0u8]);
        agg_hasher.update(&bytes);
    }

    Ok((manifest_txt, agg_hasher.finalize().to_vec()))
}

fn collect_files_recursive(
    root: &Path,
    cur: &Path,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), PluginError> {
    let rd = std::fs::read_dir(cur).map_err(|e| PluginError::Init(e.to_string()))?;
    for entry in rd {
        let entry = entry.map_err(|e| PluginError::Init(e.to_string()))?;
        let path = entry.path();
        if path.is_dir() {
            collect_files_recursive(root, &path, out)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| PluginError::Init(e.to_string()))?
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = std::fs::read(&path).map_err(|e| PluginError::Init(e.to_string()))?;
            out.insert(rel, bytes);
        }
    }
    Ok(())
}

fn run_with_large_stack<F, T>(f: F) -> Result<T, PluginError>
where
    F: FnOnce() -> Result<T, PluginError> + Send + 'static,
    T: Send + 'static,
{
    std::thread::Builder::new()
        .name("bw-pqc".to_string())
        .stack_size(8 * 1024 * 1024)
        .spawn(f)
        .map_err(|e| PluginError::Init(format!("spawn PQC thread: {e}")))?
        .join()
        .map_err(|_| PluginError::Init("PQC worker thread panicked".to_string()))?
}

/// Generates a fresh FIPS 204 ML-DSA-87 keypair for signing `.bwp` plugin bundles.
pub fn generate_mldsa87_keypair()
-> Result<(ml_dsa_87::PublicKey, ml_dsa_87::PrivateKey), PluginError> {
    run_with_large_stack(|| {
        ml_dsa_87::try_keygen()
            .map_err(|e| PluginError::Init(format!("ML-DSA-87 key generation failed: {e}")))
    })
}

/// Encodes an ML-DSA-87 public key (2,592 bytes) as algorithm-prefixed hex (`mldsa87:<hex>`).
#[must_use]
pub fn mldsa87_public_key_hex(public_key: &ml_dsa_87::PublicKey) -> String {
    format!("mldsa87:{}", hex::encode(public_key.clone().into_bytes()))
}

/// Encodes an ML-DSA-87 private key as lowercase hex.
#[must_use]
pub fn mldsa87_private_key_hex(private_key: &ml_dsa_87::PrivateKey) -> String {
    hex::encode(private_key.clone().into_bytes())
}

/// Signs an in-memory `MANIFEST.sha256` string with an ML-DSA-87 private key (hex output).
pub fn sign_manifest_mldsa87(
    signing_key: &ml_dsa_87::PrivateKey,
    manifest_sha256: &str,
) -> Result<String, PluginError> {
    let sk = signing_key.clone();
    let msg = manifest_sha256.as_bytes().to_vec();
    run_with_large_stack(move || {
        let sig = sk
            .try_sign(&msg, BWP_SIGNATURE_CONTEXT)
            .map_err(|e| PluginError::Init(format!("ML-DSA-87 signing failed: {e}")))?;
        Ok(hex::encode(sig))
    })
}

/// Generates a fresh FIPS 205 SLH-DSA-SHAKE-256f stateless hash-based keypair (Level 5).
pub fn generate_slhdsa256f_keypair() -> Result<
    (
        slh_dsa_shake_256f::PublicKey,
        slh_dsa_shake_256f::PrivateKey,
    ),
    PluginError,
> {
    slh_dsa_shake_256f::try_keygen()
        .map_err(|e| PluginError::Init(format!("SLH-DSA-SHAKE-256f key generation failed: {e}")))
}

/// Encodes an SLH-DSA-SHAKE-256f public key (64 bytes) as algorithm-prefixed hex (`slhdsa256f:<hex>`).
#[must_use]
pub fn slhdsa256f_public_key_hex(public_key: &slh_dsa_shake_256f::PublicKey) -> String {
    format!(
        "slhdsa256f:{}",
        hex::encode(public_key.clone().into_bytes())
    )
}

/// Encodes an SLH-DSA-SHAKE-256f private key as lowercase hex.
#[must_use]
pub fn slhdsa256f_private_key_hex(private_key: &slh_dsa_shake_256f::PrivateKey) -> String {
    hex::encode(private_key.clone().into_bytes())
}

/// Signs an in-memory `MANIFEST.sha256` string with an SLH-DSA-SHAKE-256f private key (hex output).
pub fn sign_manifest_slhdsa256f(
    signing_key: &slh_dsa_shake_256f::PrivateKey,
    manifest_sha256: &str,
) -> Result<String, PluginError> {
    let sk = signing_key.clone();
    let msg = manifest_sha256.as_bytes().to_vec();
    run_with_large_stack(move || {
        let sig = sk
            .try_sign(&msg, BWP_SIGNATURE_CONTEXT, true)
            .map_err(|e| PluginError::Init(format!("SLH-DSA-SHAKE-256f signing failed: {e}")))?;
        Ok(hex::encode(sig))
    })
}

#[derive(Debug, Clone)]
pub struct PackedBwpSummary {
    pub manifest: PluginManifest,
    pub out_path: PathBuf,
    pub file_count: usize,
    pub bundle_sha256: Vec<u8>,
    pub signed_algorithms: Vec<String>,
}

fn should_skip_pack_entry(rel: &str) -> bool {
    if is_signature_or_manifest_file(rel) || rel.ends_with(".bwp") {
        return true;
    }
    let first = rel.split('/').next().unwrap_or("");
    matches!(first, ".git" | "target" | "node_modules" | ".DS_Store")
        || first.starts_with('.')
        || rel.contains("/.git/")
}

fn decode_sk_hex(raw: &str, prefix: &str) -> Result<Vec<u8>, PluginError> {
    let trimmed = raw.trim();
    let hex_part = trimmed
        .strip_prefix(&format!("{prefix}:"))
        .unwrap_or(trimmed);
    hex::decode(hex_part)
        .map_err(|e| PluginError::Init(format!("invalid {prefix} secret key hex: {e}")))
}

/// Packages a plugin directory (`plugin.toml` + `plugin.wasm` + optional assets/templates) into a
/// deterministic `.bwp` zip archive with `MANIFEST.sha256` and optional post-quantum signatures.
pub fn pack_bwp_bundle(
    dir: &Path,
    out_path: &Path,
    mldsa87_sk_hex: Option<&str>,
    slhdsa256f_sk_hex: Option<&str>,
) -> Result<PackedBwpSummary, PluginError> {
    let dir = dir.to_path_buf();
    let out_path = out_path.to_path_buf();
    let mldsa87_sk_hex = mldsa87_sk_hex.map(ToOwned::to_owned);
    let slhdsa256f_sk_hex = slhdsa256f_sk_hex.map(ToOwned::to_owned);
    run_with_large_stack(move || {
        pack_bwp_bundle_inner(
            &dir,
            &out_path,
            mldsa87_sk_hex.as_deref(),
            slhdsa256f_sk_hex.as_deref(),
        )
    })
}

fn pack_bwp_bundle_inner(
    dir: &Path,
    out_path: &Path,
    mldsa87_sk_hex: Option<&str>,
    slhdsa256f_sk_hex: Option<&str>,
) -> Result<PackedBwpSummary, PluginError> {
    let manifest_path = dir.join("plugin.toml");
    let wasm_path = dir.join("plugin.wasm");
    if !manifest_path.is_file() {
        return Err(PluginError::Init(format!(
            "missing plugin.toml in '{}'",
            dir.display()
        )));
    }
    if !wasm_path.is_file() {
        return Err(PluginError::Init(format!(
            "missing plugin.wasm in '{}' (build the WASM binary first)",
            dir.display()
        )));
    }

    let toml_str = std::fs::read_to_string(&manifest_path)
        .map_err(|e| PluginError::Init(format!("read plugin.toml: {e}")))?;
    let manifest: PluginManifest = toml::from_str(&toml_str)
        .map_err(|e| PluginError::Init(format!("invalid plugin.toml: {e}")))?;
    validate_plugin_manifest(&manifest)?;

    let mut all_entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    collect_files_recursive(dir, dir, &mut all_entries)?;
    let entries: BTreeMap<String, Vec<u8>> = all_entries
        .into_iter()
        .filter(|(rel, _)| !should_skip_pack_entry(rel))
        .collect();

    if entries
        .get("plugin.wasm")
        .is_none_or(|bytes| bytes.is_empty())
    {
        return Err(PluginError::Init(
            "plugin.wasm is empty; build a valid WebAssembly module before packing".to_string(),
        ));
    }

    let mut manifest_txt = String::new();
    let mut agg_hasher = Sha256::new();
    for (rel, bytes) in &entries {
        let file_sha = hex::encode(Sha256::digest(bytes));
        manifest_txt.push_str(&format!("{file_sha}  {rel}\n"));
        agg_hasher.update(rel.as_bytes());
        agg_hasher.update([0u8]);
        agg_hasher.update(bytes);
    }
    let bundle_sha256 = agg_hasher.finalize().to_vec();

    let mut signed_algorithms = Vec::new();
    let mldsa_sig = if let Some(sk_hex) = mldsa87_sk_hex {
        let raw = decode_sk_hex(sk_hex, "mldsa87")?;
        let arr: [u8; ml_dsa_87::SK_LEN] = raw.try_into().map_err(|_| {
            PluginError::Init(format!(
                "invalid ML-DSA-87 secret key length (expected {} bytes)",
                ml_dsa_87::SK_LEN
            ))
        })?;
        let sk = ml_dsa_87::PrivateKey::try_from_bytes(arr)
            .map_err(|e| PluginError::Init(format!("invalid ML-DSA-87 secret key: {e}")))?;
        signed_algorithms.push("ml-dsa-87".to_string());
        Some(sign_manifest_mldsa87(&sk, &manifest_txt)?)
    } else {
        None
    };

    let slhdsa_sig = if let Some(sk_hex) = slhdsa256f_sk_hex {
        let raw = decode_sk_hex(sk_hex, "slhdsa256f")?;
        let arr: [u8; slh_dsa_shake_256f::SK_LEN] = raw.try_into().map_err(|_| {
            PluginError::Init(format!(
                "invalid SLH-DSA-SHAKE-256f secret key length (expected {} bytes)",
                slh_dsa_shake_256f::SK_LEN
            ))
        })?;
        let sk = slh_dsa_shake_256f::PrivateKey::try_from_bytes(arr).map_err(|e| {
            PluginError::Init(format!("invalid SLH-DSA-SHAKE-256f secret key: {e}"))
        })?;
        signed_algorithms.push("slh-dsa-shake-256f".to_string());
        Some(sign_manifest_slhdsa256f(&sk, &manifest_txt)?)
    } else {
        None
    };

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| PluginError::Init(format!("create output dir: {e}")))?;
    }

    let file = std::fs::File::create(out_path)
        .map_err(|e| PluginError::Init(format!("create '{}': {e}", out_path.display())))?;
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    for (rel, bytes) in &entries {
        zip.start_file(rel, opts)
            .map_err(|e| PluginError::Init(format!("zip entry '{rel}': {e}")))?;
        zip.write_all(bytes)
            .map_err(|e| PluginError::Init(format!("write '{rel}': {e}")))?;
    }
    zip.start_file("MANIFEST.sha256", opts)
        .map_err(|e| PluginError::Init(format!("zip MANIFEST.sha256: {e}")))?;
    zip.write_all(manifest_txt.as_bytes())
        .map_err(|e| PluginError::Init(format!("write MANIFEST.sha256: {e}")))?;

    if let Some(sig) = mldsa_sig {
        zip.start_file(BWP_SIGNATURE_FILE, opts)
            .map_err(|e| PluginError::Init(format!("zip {BWP_SIGNATURE_FILE}: {e}")))?;
        zip.write_all(sig.as_bytes())
            .map_err(|e| PluginError::Init(format!("write {BWP_SIGNATURE_FILE}: {e}")))?;
    }
    if let Some(sig) = slhdsa_sig {
        zip.start_file(BWP_SLHDSA_SIGNATURE_FILE, opts)
            .map_err(|e| PluginError::Init(format!("zip {BWP_SLHDSA_SIGNATURE_FILE}: {e}")))?;
        zip.write_all(sig.as_bytes())
            .map_err(|e| PluginError::Init(format!("write {BWP_SLHDSA_SIGNATURE_FILE}: {e}")))?;
    }
    zip.finish()
        .map_err(|e| PluginError::Init(format!("finish .bwp zip: {e}")))?;

    Ok(PackedBwpSummary {
        manifest,
        out_path: out_path.to_path_buf(),
        file_count: entries.len(),
        bundle_sha256,
        signed_algorithms,
    })
}

#[derive(Debug, Clone)]
pub struct VerifiedBwpBundle {
    pub manifest: PluginManifest,
    pub trust_tier: TrustTier,
    pub verified_algorithms: Vec<String>,
    pub bundle_sha256: Vec<u8>,
    pub files: BTreeMap<String, Vec<u8>>,
}

/// Reads `plugin.toml` and `plugin.wasm` from a `.bwp` archive for local sandbox testing,
/// checking path safety, manifest validity, and `MANIFEST.sha256` integrity without requiring
/// trusted signing keys.
pub fn read_bwp_for_local_test(bwp_path: &Path) -> Result<(PluginManifest, Vec<u8>), PluginError> {
    let file = std::fs::File::open(bwp_path)
        .map_err(|e| PluginError::Init(format!("failed to open {}: {e}", bwp_path.display())))?;
    let mut archive =
        ZipArchive::new(file).map_err(|e| PluginError::Init(format!("invalid .bwp zip: {e}")))?;

    let mut files = BTreeMap::new();
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| PluginError::Init(e.to_string()))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry
            .name()
            .map_err(|e| PluginError::Init(e.to_string()))?
            .replace('\\', "/");
        if name.starts_with('/') || name.contains("..") {
            return Err(PluginError::Init(format!(
                "unsafe path entry in .bwp bundle: '{name}'"
            )));
        }
        let mut buf = Vec::new();
        entry
            .read_to_end(&mut buf)
            .map_err(|e| PluginError::Init(e.to_string()))?;
        files.insert(name, buf);
    }

    let toml_bytes = files
        .get("plugin.toml")
        .ok_or_else(|| PluginError::Init("missing plugin.toml in .bwp bundle".to_string()))?;
    let toml_str = std::str::from_utf8(toml_bytes)
        .map_err(|e| PluginError::Init(format!("plugin.toml invalid UTF-8: {e}")))?;
    let manifest: PluginManifest = toml::from_str(toml_str)
        .map_err(|e| PluginError::Init(format!("invalid plugin.toml: {e}")))?;
    validate_plugin_manifest(&manifest)?;

    let wasm_bytes = files
        .get("plugin.wasm")
        .cloned()
        .ok_or_else(|| PluginError::Init("missing plugin.wasm in .bwp bundle".to_string()))?;

    if let Some(manifest_bytes) = files.get("MANIFEST.sha256") {
        let mut computed = String::new();
        for (rel, bytes) in &files {
            if is_signature_or_manifest_file(rel) {
                continue;
            }
            computed.push_str(&format!("{}  {rel}\n", hex::encode(Sha256::digest(bytes))));
        }
        let recorded = std::str::from_utf8(manifest_bytes).unwrap_or("");
        if recorded.replace("\r\n", "\n") != computed {
            return Err(PluginError::Init(
                "MANIFEST.sha256 checksum mismatch inside .bwp bundle".to_string(),
            ));
        }
    }

    Ok((manifest, wasm_bytes))
}

/// Verifies a `.bwp` zip archive using `SignaturePolicy::AnyPqc`.
pub fn verify_bwp_bundle(
    bwp_path: &Path,
    official_pubkey_hex: Option<&str>,
    trusted_author_keys_hex: &[String],
) -> Result<VerifiedBwpBundle, PluginError> {
    verify_bwp_bundle_with_policy(
        bwp_path,
        official_pubkey_hex,
        trusted_author_keys_hex,
        SignaturePolicy::AnyPqc,
    )
}

/// Verifies a `.bwp` zip archive (manifest + `MANIFEST.sha256` + `SIGNATURE.mldsa87` and/or
/// `SIGNATURE.slhdsa256f`) under an explicit post-quantum `SignaturePolicy`.
pub fn verify_bwp_bundle_with_policy(
    bwp_path: &Path,
    official_pubkey_hex: Option<&str>,
    trusted_author_keys_hex: &[String],
    policy: SignaturePolicy,
) -> Result<VerifiedBwpBundle, PluginError> {
    let bwp_path = bwp_path.to_path_buf();
    let official_pubkey_hex = official_pubkey_hex.map(ToOwned::to_owned);
    let trusted_author_keys_hex = trusted_author_keys_hex.to_vec();
    run_with_large_stack(move || {
        verify_bwp_bundle_with_policy_inner(
            &bwp_path,
            official_pubkey_hex.as_deref(),
            &trusted_author_keys_hex,
            policy,
        )
    })
}

fn verify_bwp_bundle_with_policy_inner(
    bwp_path: &Path,
    official_pubkey_hex: Option<&str>,
    trusted_author_keys_hex: &[String],
    policy: SignaturePolicy,
) -> Result<VerifiedBwpBundle, PluginError> {
    let file = std::fs::File::open(bwp_path)
        .map_err(|e| PluginError::Init(format!("failed to open {}: {e}", bwp_path.display())))?;
    let mut archive =
        ZipArchive::new(file).map_err(|e| PluginError::Init(format!("invalid .bwp zip: {e}")))?;

    let mut files = BTreeMap::new();
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| PluginError::Init(e.to_string()))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry
            .name()
            .map_err(|e| PluginError::Init(e.to_string()))?
            .replace('\\', "/");
        if name.starts_with('/') || name.contains("..") {
            return Err(PluginError::Init(format!(
                "unsafe path entry in .bwp bundle: '{name}'"
            )));
        }
        let mut buf = Vec::new();
        entry
            .read_to_end(&mut buf)
            .map_err(|e| PluginError::Init(e.to_string()))?;
        files.insert(name, buf);
    }

    let toml_bytes = files
        .get("plugin.toml")
        .ok_or_else(|| PluginError::Init("missing plugin.toml in .bwp bundle".to_string()))?;
    let toml_str = std::str::from_utf8(toml_bytes)
        .map_err(|e| PluginError::Init(format!("plugin.toml invalid UTF-8: {e}")))?;
    let manifest: PluginManifest = toml::from_str(toml_str)
        .map_err(|e| PluginError::Init(format!("invalid plugin.toml: {e}")))?;
    validate_plugin_manifest(&manifest)?;

    if !files.contains_key("plugin.wasm") {
        return Err(PluginError::Init(
            "missing plugin.wasm in .bwp bundle".to_string(),
        ));
    }

    // Recompute canonical MANIFEST.sha256 over all files (excluding MANIFEST & SIGNATURE)
    let mut computed_manifest = String::new();
    let mut agg_hasher = Sha256::new();
    for (rel, bytes) in &files {
        if is_signature_or_manifest_file(rel) {
            continue;
        }
        let file_sha = hex::encode(Sha256::digest(bytes));
        computed_manifest.push_str(&format!("{file_sha}  {rel}\n"));
        agg_hasher.update(rel.as_bytes());
        agg_hasher.update([0u8]);
        agg_hasher.update(bytes);
    }
    let bundle_sha256 = agg_hasher.finalize().to_vec();

    if let Some(manifest_bytes) = files.get("MANIFEST.sha256") {
        let recorded = std::str::from_utf8(manifest_bytes).unwrap_or("");
        if recorded.replace("\r\n", "\n") != computed_manifest {
            return Err(PluginError::Init(
                "MANIFEST.sha256 checksum mismatch inside .bwp bundle".to_string(),
            ));
        }
    }

    let official_keys: Vec<String> = official_pubkey_hex
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let mut verified_algorithms = Vec::new();
    let mut verified_tiers = Vec::new();

    if let Some(sig_bytes) = files.get(BWP_SIGNATURE_FILE) {
        let tier = verify_mldsa87_file(
            sig_bytes,
            computed_manifest.as_bytes(),
            &official_keys,
            trusted_author_keys_hex,
        )?;
        verified_algorithms.push("ml-dsa-87".to_string());
        verified_tiers.push(tier);
    }

    if let Some(sig_bytes) = files.get(BWP_SLHDSA_SIGNATURE_FILE) {
        let tier = verify_slhdsa256f_file(
            sig_bytes,
            computed_manifest.as_bytes(),
            &official_keys,
            trusted_author_keys_hex,
        )?;
        verified_algorithms.push("slh-dsa-shake-256f".to_string());
        verified_tiers.push(tier);
    }

    let trust_tier = if !verified_tiers.is_empty() {
        if policy == SignaturePolicy::RequireDualPqc
            && !(verified_algorithms.iter().any(|a| a == "ml-dsa-87")
                && verified_algorithms
                    .iter()
                    .any(|a| a == "slh-dsa-shake-256f"))
        {
            return Err(PluginError::Init(
                "plugins.signature_policy = 'require_dual_pqc' requires BOTH SIGNATURE.mldsa87 (lattice) AND SIGNATURE.slhdsa256f (hash-based)"
                    .to_string(),
            ));
        }
        if verified_tiers
            .iter()
            .all(|t| *t == TrustTier::VerifiedOfficial)
        {
            TrustTier::VerifiedOfficial
        } else {
            TrustTier::AuthorSigned
        }
    } else if files.contains_key("SIGNATURE.ed25519") {
        return Err(PluginError::Init(
            "Legacy SIGNATURE.ed25519 is rejected; re-sign bundle with FIPS 204 ML-DSA-87 (SIGNATURE.mldsa87) and/or FIPS 205 SLH-DSA-SHAKE-256f (SIGNATURE.slhdsa256f)"
                .to_string(),
        ));
    } else {
        TrustTier::UnsignedLocal
    };

    Ok(VerifiedBwpBundle {
        manifest,
        trust_tier,
        verified_algorithms,
        bundle_sha256,
        files,
    })
}

fn verify_mldsa87_file(
    sig_bytes: &[u8],
    msg: &[u8],
    official_keys: &[String],
    trusted_author_keys: &[String],
) -> Result<TrustTier, PluginError> {
    let sig_hex = std::str::from_utf8(sig_bytes)
        .map_err(|_| PluginError::Init("invalid UTF-8 in SIGNATURE.mldsa87".to_string()))?
        .trim();
    let sig_raw = hex::decode(sig_hex)
        .map_err(|e| PluginError::Init(format!("invalid SIGNATURE.mldsa87 hex: {e}")))?;
    let sig: [u8; ml_dsa_87::SIG_LEN] = sig_raw.try_into().map_err(|_| {
        PluginError::Init(format!(
            "invalid ML-DSA-87 signature length (expected {} bytes)",
            ml_dsa_87::SIG_LEN
        ))
    })?;

    if official_keys
        .iter()
        .any(|k| verify_mldsa87_with_key(k, msg, &sig))
    {
        Ok(TrustTier::VerifiedOfficial)
    } else if trusted_author_keys
        .iter()
        .any(|k| verify_mldsa87_with_key(k, msg, &sig))
    {
        Ok(TrustTier::AuthorSigned)
    } else {
        Err(PluginError::Init(
            "SIGNATURE.mldsa87 did not verify under any trusted ML-DSA-87 signing key".to_string(),
        ))
    }
}

fn verify_slhdsa256f_file(
    sig_bytes: &[u8],
    msg: &[u8],
    official_keys: &[String],
    trusted_author_keys: &[String],
) -> Result<TrustTier, PluginError> {
    let sig_hex = std::str::from_utf8(sig_bytes)
        .map_err(|_| PluginError::Init("invalid UTF-8 in SIGNATURE.slhdsa256f".to_string()))?
        .trim();
    let sig_raw = hex::decode(sig_hex)
        .map_err(|e| PluginError::Init(format!("invalid SIGNATURE.slhdsa256f hex: {e}")))?;
    let sig: [u8; slh_dsa_shake_256f::SIG_LEN] = sig_raw.try_into().map_err(|_| {
        PluginError::Init(format!(
            "invalid SLH-DSA-SHAKE-256f signature length (expected {} bytes)",
            slh_dsa_shake_256f::SIG_LEN
        ))
    })?;

    if official_keys
        .iter()
        .any(|k| verify_slhdsa256f_with_key(k, msg, &sig))
    {
        Ok(TrustTier::VerifiedOfficial)
    } else if trusted_author_keys
        .iter()
        .any(|k| verify_slhdsa256f_with_key(k, msg, &sig))
    {
        Ok(TrustTier::AuthorSigned)
    } else {
        Err(PluginError::Init(
            "SIGNATURE.slhdsa256f did not verify under any trusted SLH-DSA-SHAKE-256f signing key"
                .to_string(),
        ))
    }
}

fn verify_mldsa87_with_key(pubkey_spec: &str, msg: &[u8], sig: &[u8; ml_dsa_87::SIG_LEN]) -> bool {
    let trimmed = pubkey_spec.trim();
    let hex_part = match trimmed.split_once(':') {
        Some((alg, rest)) if alg.eq_ignore_ascii_case("mldsa87") => rest.trim(),
        Some(_) => return false,
        None => trimmed,
    };
    let Ok(bytes) = hex::decode(hex_part) else {
        return false;
    };
    let Ok(arr): Result<[u8; ml_dsa_87::PK_LEN], _> = bytes.try_into() else {
        return false;
    };
    let Ok(pk) = ml_dsa_87::PublicKey::try_from_bytes(arr) else {
        return false;
    };
    pk.verify(msg, sig, BWP_SIGNATURE_CONTEXT)
}

fn verify_slhdsa256f_with_key(
    pubkey_spec: &str,
    msg: &[u8],
    sig: &[u8; slh_dsa_shake_256f::SIG_LEN],
) -> bool {
    let trimmed = pubkey_spec.trim();
    let hex_part = match trimmed.split_once(':') {
        Some((alg, rest)) if alg.eq_ignore_ascii_case("slhdsa256f") => rest.trim(),
        Some(_) => return false,
        None => trimmed,
    };
    let Ok(bytes) = hex::decode(hex_part) else {
        return false;
    };
    let Ok(arr): Result<[u8; slh_dsa_shake_256f::PK_LEN], _> = bytes.try_into() else {
        return false;
    };
    let Ok(pk) = slh_dsa_shake_256f::PublicKey::try_from_bytes(arr) else {
        return false;
    };
    pk.verify(msg, sig, BWP_SIGNATURE_CONTEXT)
}

pub fn validate_plugin_manifest(m: &PluginManifest) -> Result<(), PluginError> {
    if m.id.is_empty()
        || m.id.len() > 64
        || !m
            .id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(PluginError::Init(format!(
            "invalid plugin id '{}': must match ^[a-z0-9_]+$",
            m.id
        )));
    }
    if m.api_compat.trim() != "1" {
        return Err(PluginError::Init(format!(
            "plugin '{}' api_compat '{}' != '1'",
            m.id, m.api_compat
        )));
    }
    Ok(())
}

/// Extracts and installs a verified `.bwp` bundle into `{plugins_dir}/{id}/`, backing up any
/// previous install to `.rollback/` and restoring automatically if verification fails.
pub fn install_bwp_bundle(
    bwp_path: &Path,
    plugins_dir: &Path,
    official_pubkey_hex: Option<&str>,
    trusted_author_keys_hex: &[String],
    allow_unsigned: bool,
) -> Result<VerifiedBwpBundle, PluginError> {
    install_bwp_bundle_with_policy(
        bwp_path,
        plugins_dir,
        official_pubkey_hex,
        trusted_author_keys_hex,
        allow_unsigned,
        SignaturePolicy::AnyPqc,
    )
}

/// Extracts and installs a verified `.bwp` bundle enforcing an explicit post-quantum `SignaturePolicy`.
pub fn install_bwp_bundle_with_policy(
    bwp_path: &Path,
    plugins_dir: &Path,
    official_pubkey_hex: Option<&str>,
    trusted_author_keys_hex: &[String],
    allow_unsigned: bool,
    policy: SignaturePolicy,
) -> Result<VerifiedBwpBundle, PluginError> {
    let verified = verify_bwp_bundle_with_policy(
        bwp_path,
        official_pubkey_hex,
        trusted_author_keys_hex,
        policy,
    )?;
    if verified.trust_tier == TrustTier::UnsignedLocal && !allow_unsigned {
        return Err(PluginError::Init(format!(
            "unsigned .bwp bundle '{}' blocked (plugins.allow_unsigned = false)",
            verified.manifest.id
        )));
    }

    let target_dir = plugins_dir.join(&verified.manifest.id);
    let rollback_dir = plugins_dir
        .join(".rollback")
        .join(&verified.manifest.id)
        .join("prev");

    if target_dir.exists() {
        if rollback_dir.exists() {
            let _ = std::fs::remove_dir_all(&rollback_dir);
        }
        if let Some(parent) = rollback_dir.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::rename(&target_dir, &rollback_dir)
            .map_err(|e| PluginError::Init(format!("backup before upgrade failed: {e}")))?;
    }

    if let Err(err) = write_bundle_files(&target_dir, &verified.files) {
        let _ = std::fs::remove_dir_all(&target_dir);
        if rollback_dir.exists() {
            let _ = std::fs::rename(&rollback_dir, &target_dir);
        }
        return Err(err);
    }

    Ok(verified)
}

fn write_bundle_files(
    target_dir: &Path,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<(), PluginError> {
    std::fs::create_dir_all(target_dir).map_err(|e| PluginError::Init(e.to_string()))?;
    for (rel, bytes) in files {
        let out_path = target_dir.join(rel);
        if let Some(p) = out_path.parent() {
            std::fs::create_dir_all(p).map_err(|e| PluginError::Init(e.to_string()))?;
        }
        std::fs::write(&out_path, bytes).map_err(|e| PluginError::Init(e.to_string()))?;
    }
    Ok(())
}

/// Checks pinned disk WASM plugins against `installed_plugins.bundle_sha256` and returns
/// `(plugin_id, expected_hex, observed_hex)` for any tampered plugin (which is quarantined).
pub async fn verify_pinned_disk_plugins(
    pool: &PgPool,
    plugins_dir: &Path,
) -> Vec<(String, String, String)> {
    let mut tampered = Vec::new();
    let Ok(installed) = InstalledPluginRepo::list_all(pool).await else {
        return tampered;
    };

    for rec in installed {
        if rec.source_kind == "builtin" || rec.status != "enabled" {
            continue;
        }
        let dir = plugins_dir.join(&rec.plugin_id);
        let Some(expected_bytes) = rec.bundle_sha256.as_ref() else {
            continue;
        };
        let expected_hex = hex::encode(expected_bytes);
        match compute_dir_manifest_sha256(&dir) {
            Ok((_txt, observed)) => {
                if observed != *expected_bytes {
                    let obs_hex = hex::encode(&observed);
                    let _ = InstalledPluginRepo::quarantine(
                        pool,
                        &rec.plugin_id,
                        "Disk bundle SHA-256 mismatch with pinned installation hash",
                    )
                    .await;
                    tampered.push((rec.plugin_id, expected_hex, obs_hex));
                }
            }
            Err(e) => {
                let _ = InstalledPluginRepo::quarantine(
                    pool,
                    &rec.plugin_id,
                    &format!("Disk bundle unreadable: {e}"),
                )
                .await;
                tampered.push((rec.plugin_id, expected_hex, "missing".to_string()));
            }
        }
    }
    tampered
}

#[derive(Debug, Clone)]
pub struct DiskWasmPluginSummary {
    pub manifest: PluginManifest,
    pub dir: PathBuf,
    pub bundle_sha256: Vec<u8>,
    pub trust_tier: TrustTier,
    pub db_record: Option<InstalledPluginRecord>,
}

/// Scans `plugins_dir` and returns discovered WASM bundles with their DB state & trust tier.
pub async fn scan_disk_wasm_plugins(
    pool: &PgPool,
    plugins_dir: &Path,
    official_pubkey_hex: Option<&str>,
    trusted_author_keys_hex: &[String],
) -> Vec<DiskWasmPluginSummary> {
    let mut out = Vec::new();
    if !plugins_dir.is_dir() {
        return out;
    }
    let Ok(entries) = std::fs::read_dir(plugins_dir) else {
        return out;
    };

    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        if dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'))
        {
            continue;
        }
        let manifest_path = dir.join("plugin.toml");
        let wasm_path = dir.join("plugin.wasm");
        if !manifest_path.is_file() || !wasm_path.is_file() {
            continue;
        }
        let Ok(toml_str) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        let Ok(manifest) = toml::from_str::<PluginManifest>(&toml_str) else {
            continue;
        };
        if validate_plugin_manifest(&manifest).is_err() {
            continue;
        }
        let Ok((computed_txt, bundle_sha256)) = compute_dir_manifest_sha256(&dir) else {
            continue;
        };
        let official_keys: Vec<String> = official_pubkey_hex
            .map(|raw| {
                raw.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let mldsa_path = dir.join(BWP_SIGNATURE_FILE);
        let slhdsa_path = dir.join(BWP_SLHDSA_SIGNATURE_FILE);
        let mut disk_tiers = Vec::new();
        if mldsa_path.is_file()
            && let Ok(bytes) = std::fs::read(&mldsa_path)
            && let Ok(t) = verify_mldsa87_file(
                &bytes,
                computed_txt.as_bytes(),
                &official_keys,
                trusted_author_keys_hex,
            )
        {
            disk_tiers.push(t);
        }
        if slhdsa_path.is_file()
            && let Ok(bytes) = std::fs::read(&slhdsa_path)
            && let Ok(t) = verify_slhdsa256f_file(
                &bytes,
                computed_txt.as_bytes(),
                &official_keys,
                trusted_author_keys_hex,
            )
        {
            disk_tiers.push(t);
        }
        let trust_tier = if disk_tiers.is_empty() {
            TrustTier::UnsignedLocal
        } else if disk_tiers.iter().all(|t| *t == TrustTier::VerifiedOfficial) {
            TrustTier::VerifiedOfficial
        } else {
            TrustTier::AuthorSigned
        };

        let db_record = InstalledPluginRepo::get(pool, &manifest.id)
            .await
            .ok()
            .flatten();
        out.push(DiskWasmPluginSummary {
            manifest,
            dir,
            bundle_sha256,
            trust_tier,
            db_record,
        });
    }
    out.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    out
}

/// Sandboxed `extism` WASM plugin implementing `BoardwrightPlugin`.
pub struct WasmPluginAdapter {
    meta_id: &'static str,
    meta_name: &'static str,
    meta_version: &'static str,
    meta_desc: &'static str,
    manifest: PluginManifest,
    limits: WasmLimitsConfig,
    plugin: Mutex<Plugin>,
    breaker: Arc<WasmCircuitBreaker>,
}

impl WasmPluginAdapter {
    pub fn from_dir(
        dir: &Path,
        limits: WasmLimitsConfig,
        approved_http_hosts: &[String],
    ) -> Result<Self, PluginError> {
        let toml_str = std::fs::read_to_string(dir.join("plugin.toml"))
            .map_err(|e| PluginError::Init(e.to_string()))?;
        let manifest: PluginManifest =
            toml::from_str(&toml_str).map_err(|e| PluginError::Init(e.to_string()))?;
        validate_plugin_manifest(&manifest)?;

        let wasm_bytes =
            std::fs::read(dir.join("plugin.wasm")).map_err(|e| PluginError::Init(e.to_string()))?;
        Self::from_wasm_bytes(manifest, &wasm_bytes, limits, approved_http_hosts)
    }

    pub fn from_wasm_bytes(
        manifest: PluginManifest,
        wasm_bytes: &[u8],
        limits: WasmLimitsConfig,
        approved_http_hosts: &[String],
    ) -> Result<Self, PluginError> {
        validate_plugin_manifest(&manifest)?;

        let pages = limits.max_memory_mib.saturating_mul(16).max(16);
        let mut ext_manifest = Manifest::new([Wasm::data(wasm_bytes.to_vec())])
            .with_memory_max(pages)
            .with_timeout(Duration::from_millis(limits.event_timeout_ms.max(10)));
        if !approved_http_hosts.is_empty() {
            ext_manifest = ext_manifest.with_allowed_hosts(approved_http_hosts.iter().cloned());
        }

        let plugin = PluginBuilder::new(ext_manifest)
            .with_wasi(false)
            .with_function_in_namespace(
                "extism:host/user",
                "bw_log",
                [ValType::I64],
                [],
                UserData::new(manifest.id.clone()),
                |plugin, inputs, _outputs, user_data| {
                    let plugin_id = user_data
                        .get()
                        .ok()
                        .and_then(|g| g.lock().ok().map(|s| s.clone()))
                        .unwrap_or_else(|| "wasm".to_string());
                    if let Some(Val::I64(ptr)) = inputs.first()
                        && let Ok(msg) = plugin.memory_get_val::<String>(&Val::I64(*ptr))
                    {
                        tracing::info!(plugin_id = %plugin_id, "wasm plugin log: {msg}");
                    }
                    Ok(())
                },
            )
            .build()
            .map_err(|e| {
                PluginError::Init(format!("extism init failed for '{}': {e}", manifest.id))
            })?;

        Ok(Self {
            meta_id: Box::leak(manifest.id.clone().into_boxed_str()),
            meta_name: Box::leak(manifest.name.clone().into_boxed_str()),
            meta_version: Box::leak(manifest.version.clone().into_boxed_str()),
            meta_desc: Box::leak(manifest.description.clone().into_boxed_str()),
            manifest,
            limits,
            plugin: Mutex::new(plugin),
            breaker: Arc::new(WasmCircuitBreaker::default()),
        })
    }

    fn call_json_hook(
        &self,
        fn_name: &str,
        input_json: &str,
    ) -> Result<Option<String>, PluginError> {
        if self.breaker.is_tripped() {
            return Err(PluginError::Execution(format!(
                "plugin '{}' circuit breaker is open",
                self.meta_id
            )));
        }
        let mut guard = self.plugin.lock().unwrap_or_else(|p| p.into_inner());
        if !guard.function_exists(fn_name) {
            return Ok(None);
        }
        match guard.call::<&str, String>(fn_name, input_json) {
            Ok(out) => Ok(Some(out)),
            Err(err) => {
                self.breaker.record_failure(
                    self.limits.circuit_breaker_failures,
                    self.limits.circuit_breaker_window_seconds,
                );
                Err(PluginError::Execution(format!(
                    "wasm call '{fn_name}' failed: {err}"
                )))
            }
        }
    }

    #[must_use]
    pub fn circuit_breaker_tripped(&self) -> bool {
        self.breaker.is_tripped()
    }
}

#[async_trait]
impl BoardwrightPlugin for WasmPluginAdapter {
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            id: self.meta_id,
            name: self.meta_name,
            version: self.meta_version,
            description: self.meta_desc,
            default_enabled: false,
        }
    }

    fn permissions(&self) -> Vec<PluginPermissionDef> {
        self.manifest
            .permissions
            .iter()
            .map(|p| PluginPermissionDef {
                key: p.key.clone(),
                scope: if p.scope == "global" {
                    PermissionScope::Global
                } else {
                    PermissionScope::Board
                },
                description: p.description.clone(),
                default_member_effect: if p.default_groups.iter().any(|g| g == "Registered Members")
                {
                    Some(PermissionEffect::Allow)
                } else {
                    None
                },
            })
            .collect()
    }

    async fn before_post_create(
        &self,
        input: &PostGuardInput,
    ) -> Result<ModerationDecision, PluginError> {
        let json =
            serde_json::to_string(input).map_err(|e| PluginError::Execution(e.to_string()))?;
        let Some(resp) = self.call_json_hook("bw_before_post_create", &json)? else {
            return Ok(ModerationDecision::Allow);
        };
        serde_json::from_str::<ModerationDecision>(&resp)
            .map_err(|e| PluginError::Execution(format!("invalid guard decision JSON: {e}")))
    }

    async fn before_user_register(
        &self,
        input: &RegistrationGuardInput,
    ) -> Result<ModerationDecision, PluginError> {
        let json =
            serde_json::to_string(input).map_err(|e| PluginError::Execution(e.to_string()))?;
        let Some(resp) = self.call_json_hook("bw_before_user_register", &json)? else {
            return Ok(ModerationDecision::Allow);
        };
        serde_json::from_str::<ModerationDecision>(&resp)
            .map_err(|e| PluginError::Execution(format!("invalid guard decision JSON: {e}")))
    }

    async fn on_post_rendered(&self, html: String) -> Result<String, PluginError> {
        let Some(out) = self.call_json_hook("bw_on_post_rendered", &html)? else {
            return Ok(html);
        };
        Ok(sanitize_html(&out))
    }

    async fn on_event(&self, event: &DomainEvent) -> Result<(), PluginError> {
        let json =
            serde_json::to_string(event).map_err(|e| PluginError::Execution(e.to_string()))?;
        let _ = self.call_json_hook("bw_on_event", &json)?;
        Ok(())
    }

    async fn render_slot(
        &self,
        slot: UiSlot,
        ctx: &SlotContext,
    ) -> Result<Option<String>, PluginError> {
        let payload = serde_json::json!({ "slot": slot, "ctx": ctx }).to_string();
        let Some(raw) = self.call_json_hook("bw_render_slot", &payload)? else {
            return Ok(None);
        };
        if raw.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(sanitize_html(&raw)))
    }
}
