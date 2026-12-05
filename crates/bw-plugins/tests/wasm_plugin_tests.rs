use std::io::Write as _;

use bw_core::plugin::{BoardwrightPlugin, SlotContext, UiSlot};
use bw_db::plugins::InstalledPluginRepo;
use bw_plugins::wasm::{
    BWP_SIGNATURE_FILE, BWP_SLHDSA_SIGNATURE_FILE, PluginManifest, SignaturePolicy, TrustTier,
    WasmCircuitBreaker, WasmLimitsConfig, WasmPluginAdapter, compute_dir_manifest_sha256,
    diff_capabilities, generate_mldsa87_keypair, generate_slhdsa256f_keypair, install_bwp_bundle,
    mldsa87_public_key_hex, sign_manifest_mldsa87, sign_manifest_slhdsa256f,
    slhdsa256f_public_key_hex, verify_bwp_bundle, verify_bwp_bundle_with_policy,
    verify_pinned_disk_plugins,
};
use fips204::ml_dsa_87;
use fips205::slh_dsa_shake_256f;
use serde_json::json;
use sqlx::PgPool;
use tempfile::TempDir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn minimal_manifest(id: &str) -> PluginManifest {
    PluginManifest {
        id: id.to_string(),
        name: "Synthetic Test WASM Plugin".to_string(),
        version: "1.0.0".to_string(),
        author: "Synthetic Author".to_string(),
        description: "Clean-room test WASM module".to_string(),
        api_compat: "1".to_string(),
        capabilities: vec!["ui_slots".to_string()],
        http_allowlist: Vec::new(),
        permissions: Vec::new(),
        settings_schema: Vec::new(),
    }
}

/// Compiles a minimal Extism guest WASM module exporting `bw_render_slot () -> i32`
/// that emits `<script>alert(1)</script><b>Safe</b>` into Extism output memory.
fn compile_xss_slot_wasm() -> Vec<u8> {
    let wat_src = r#"
(module
  (import "extism:host/env" "alloc" (func $alloc (param i64) (result i64)))
  (import "extism:host/env" "store_u8" (func $store_u8 (param i64 i32)))
  (import "extism:host/env" "output_set" (func $output_set (param i64 i64)))
  (memory (export "memory") 1)
  (data (i32.const 0) "<script>alert(1)</script><b>Safe</b>")
  (func (export "bw_render_slot") (result i32)
    (local $ptr i64)
    (local $i i32)
    (local.set $ptr (call $alloc (i64.const 36)))
    (local.set $i (i32.const 0))
    (loop $copy
      (call $store_u8
        (i64.add (local.get $ptr) (i64.extend_i32_u (local.get $i)))
        (i32.load8_u (local.get $i))
      )
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $copy (i32.lt_u (local.get $i) (i32.const 36)))
    )
    (call $output_set (local.get $ptr) (i64.const 36))
    (i32.const 0)
  )
)
"#;
    wat::parse_str(wat_src).expect("valid WAT test module")
}

fn build_signed_bwp(
    dir: &TempDir,
    id: &str,
    wasm_bytes: &[u8],
    signing_key: Option<&ml_dsa_87::PrivateKey>,
    tamper_manifest_txt: bool,
    inject_legacy_ed25519: bool,
) -> (std::path::PathBuf, Vec<u8>) {
    let stage = dir.path().join(format!("stage_{id}"));
    std::fs::create_dir_all(&stage).expect("create stage dir");

    let toml_body = format!(
        "id = \"{id}\"\nname = \"Synthetic Plugin\"\nversion = \"1.0.0\"\nauthor = \"Synthetic\"\ndescription = \"Test\"\napi_compat = \"1\"\ncapabilities = [\"ui_slots\"]\n"
    );
    std::fs::write(stage.join("plugin.toml"), toml_body.as_bytes()).expect("write plugin.toml");
    std::fs::write(stage.join("plugin.wasm"), wasm_bytes).expect("write plugin.wasm");

    let (mut manifest_txt, bundle_sha256) =
        compute_dir_manifest_sha256(&stage).expect("compute manifest");
    if tamper_manifest_txt {
        manifest_txt.push_str("deadbeef  extra.txt\n");
    }

    let bwp_path = dir.path().join(format!("{id}.bwp"));
    let file = std::fs::File::create(&bwp_path).expect("create .bwp");
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default();

    zip.start_file("plugin.toml", opts).expect("start toml");
    zip.write_all(toml_body.as_bytes()).expect("write toml");
    zip.start_file("plugin.wasm", opts).expect("start wasm");
    zip.write_all(wasm_bytes).expect("write wasm");
    zip.start_file("MANIFEST.sha256", opts)
        .expect("start manifest");
    zip.write_all(manifest_txt.as_bytes())
        .expect("write manifest");

    if let Some(sk) = signing_key {
        let sig_hex = sign_manifest_mldsa87(sk, &manifest_txt).expect("sign ML-DSA-87");
        zip.start_file(BWP_SIGNATURE_FILE, opts).expect("start sig");
        zip.write_all(sig_hex.as_bytes()).expect("write sig");
    } else if inject_legacy_ed25519 {
        zip.start_file("SIGNATURE.ed25519", opts)
            .expect("start legacy sig");
        zip.write_all(b"00".repeat(64).as_slice())
            .expect("write legacy sig");
    }

    zip.finish().expect("finish zip");
    (bwp_path, bundle_sha256)
}

#[test]
fn bwp_mldsa87_verification_tiers_legacy_rejection_and_tamper_rejection() {
    let tmp = TempDir::new().expect("tempdir");
    let (official_pk, official_sk) =
        generate_mldsa87_keypair().expect("official ML-DSA-87 keypair");
    let official_pk_hex = mldsa87_public_key_hex(&official_pk);
    let (author_pk, author_sk) = generate_mldsa87_keypair().expect("author ML-DSA-87 keypair");
    let author_pk_hex = mldsa87_public_key_hex(&author_pk);

    let wasm = compile_xss_slot_wasm();
    let (official_bwp, _) = build_signed_bwp(
        &tmp,
        "official_mod",
        &wasm,
        Some(&official_sk),
        false,
        false,
    );
    let verified = verify_bwp_bundle(&official_bwp, Some(&official_pk_hex), &[])
        .expect("verify official .bwp");
    assert_eq!(verified.trust_tier, TrustTier::VerifiedOfficial);

    let (author_bwp, _) =
        build_signed_bwp(&tmp, "author_mod", &wasm, Some(&author_sk), false, false);
    let verified_author = verify_bwp_bundle(
        &author_bwp,
        Some(&official_pk_hex),
        std::slice::from_ref(&author_pk_hex),
    )
    .expect("verify author .bwp");
    assert_eq!(verified_author.trust_tier, TrustTier::AuthorSigned);

    // Reject unknown ML-DSA-87 signer
    let err = verify_bwp_bundle(&author_bwp, Some(&official_pk_hex), &[])
        .expect_err("unknown signer must fail");
    assert!(err.to_string().contains("did not verify"));

    // Reject tampered MANIFEST.sha256
    let (tampered_bwp, _) =
        build_signed_bwp(&tmp, "tampered_mod", &wasm, Some(&official_sk), true, false);
    let err_tamper = verify_bwp_bundle(&tampered_bwp, Some(&official_pk_hex), &[])
        .expect_err("tampered MANIFEST.sha256 must fail");
    assert!(err_tamper.to_string().contains("checksum mismatch"));

    // Reject deprecated Ed25519-only bundles explicitly
    let (legacy_bwp, _) = build_signed_bwp(&tmp, "legacy_mod", &wasm, None, false, true);
    let err_legacy = verify_bwp_bundle(&legacy_bwp, Some(&official_pk_hex), &[])
        .expect_err("legacy SIGNATURE.ed25519 must be rejected");
    assert!(err_legacy.to_string().contains("ML-DSA-87"));
}

#[test]
fn dual_family_pqc_lattice_plus_hash_based_policy_and_downgrade_protection() {
    let tmp = TempDir::new().expect("tempdir");
    let (mldsa_pk, mldsa_sk) = generate_mldsa87_keypair().expect("ml-dsa-87 keypair");
    let (slh_pk, slh_sk) = generate_slhdsa256f_keypair().expect("slh-dsa-256f keypair");
    let (untrusted_slh_pk, untrusted_slh_sk) =
        generate_slhdsa256f_keypair().expect("untrusted slh-dsa keypair");
    let _ = untrusted_slh_pk;

    let mldsa_pk_hex = mldsa87_public_key_hex(&mldsa_pk);
    let slh_pk_hex = slhdsa256f_public_key_hex(&slh_pk);
    let dual_official = format!("{mldsa_pk_hex},{slh_pk_hex}");

    let wasm = compile_xss_slot_wasm();
    let stage = tmp.path().join("stage_dual");
    std::fs::create_dir_all(&stage).expect("stage");
    let toml_body =
        "id = \"dual_pqc\"\nname = \"Dual PQC\"\nversion = \"1.0.0\"\napi_compat = \"1\"\n";
    std::fs::write(stage.join("plugin.toml"), toml_body.as_bytes()).expect("toml");
    std::fs::write(stage.join("plugin.wasm"), &wasm).expect("wasm");
    let (manifest_txt, _) = compute_dir_manifest_sha256(&stage).expect("manifest");

    let sig_mldsa = sign_manifest_mldsa87(&mldsa_sk, &manifest_txt).expect("sign mldsa");
    let sig_slh = sign_manifest_slhdsa256f(&slh_sk, &manifest_txt).expect("sign slhdsa");
    let sig_slh_bad =
        sign_manifest_slhdsa256f(&untrusted_slh_sk, &manifest_txt).expect("sign bad slhdsa");

    let write_zip = |name: &str, mldsa: Option<&str>, slh: Option<&str>| {
        let path = tmp.path().join(name);
        let f = std::fs::File::create(&path).expect("zip");
        let mut z = ZipWriter::new(f);
        let opts = SimpleFileOptions::default();
        z.start_file("plugin.toml", opts).expect("toml");
        z.write_all(toml_body.as_bytes()).expect("w");
        z.start_file("plugin.wasm", opts).expect("wasm");
        z.write_all(&wasm).expect("w");
        z.start_file("MANIFEST.sha256", opts).expect("m");
        z.write_all(manifest_txt.as_bytes()).expect("w");
        if let Some(s) = mldsa {
            z.start_file(BWP_SIGNATURE_FILE, opts).expect("mldsa");
            z.write_all(s.as_bytes()).expect("w");
        }
        if let Some(s) = slh {
            z.start_file(BWP_SLHDSA_SIGNATURE_FILE, opts).expect("slh");
            z.write_all(s.as_bytes()).expect("w");
        }
        z.finish().expect("finish");
        path
    };

    // 1. SLH-DSA-only (hash-based) bundle succeeds under AnyPqc, blocked under RequireDualPqc
    let slh_only = write_zip("slh_only.bwp", None, Some(&sig_slh));
    let v_slh = verify_bwp_bundle_with_policy(
        &slh_only,
        Some(&dual_official),
        &[],
        SignaturePolicy::AnyPqc,
    )
    .expect("slh-only passes AnyPqc");
    assert_eq!(v_slh.trust_tier, TrustTier::VerifiedOfficial);
    assert_eq!(v_slh.verified_algorithms, vec!["slh-dsa-shake-256f"]);

    let err_dual_missing = verify_bwp_bundle_with_policy(
        &slh_only,
        Some(&dual_official),
        &[],
        SignaturePolicy::RequireDualPqc,
    )
    .expect_err("single PQC must fail RequireDualPqc");
    assert!(err_dual_missing.to_string().contains("require_dual_pqc"));

    // 2. Dual-signed (ML-DSA-87 + SLH-DSA-SHAKE-256f) passes RequireDualPqc
    let dual_bwp = write_zip("dual.bwp", Some(&sig_mldsa), Some(&sig_slh));
    let v_dual = verify_bwp_bundle_with_policy(
        &dual_bwp,
        Some(&dual_official),
        &[],
        SignaturePolicy::RequireDualPqc,
    )
    .expect("dual bundle passes RequireDualPqc");
    assert_eq!(v_dual.trust_tier, TrustTier::VerifiedOfficial);
    assert_eq!(
        v_dual.verified_algorithms,
        vec!["ml-dsa-87", "slh-dsa-shake-256f"]
    );

    // 3. Downgrade / partial-tamper test: valid ML-DSA + untrusted SLH-DSA fails even under AnyPqc
    let bad_dual = write_zip("bad_dual.bwp", Some(&sig_mldsa), Some(&sig_slh_bad));
    assert!(
        verify_bwp_bundle_with_policy(
            &bad_dual,
            Some(&dual_official),
            &[],
            SignaturePolicy::AnyPqc,
        )
        .is_err()
    );
    let _ = slh_dsa_shake_256f::PK_LEN;
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn installed_wasm_tamper_detection_quarantines_plugin(pool: PgPool) {
    let tmp = TempDir::new().expect("tempdir");
    let plugins_dir = tmp.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).expect("mkdir plugins");

    let (pk, sk) = generate_mldsa87_keypair().expect("ML-DSA-87 keypair");
    let pk_hex = mldsa87_public_key_hex(&pk);
    let wasm = compile_xss_slot_wasm();
    let (bwp_path, bundle_sha256) =
        build_signed_bwp(&tmp, "pinned_sample", &wasm, Some(&sk), false, false);

    let installed = install_bwp_bundle(&bwp_path, &plugins_dir, Some(&pk_hex), &[], false)
        .expect("install .bwp");
    assert_eq!(installed.bundle_sha256, bundle_sha256);

    InstalledPluginRepo::enable_and_pin(
        &pool,
        "pinned_sample",
        "1.0.0",
        installed.trust_tier.db_source_kind(),
        &installed.bundle_sha256,
        &installed.manifest.capabilities,
        &installed.manifest.http_allowlist,
    )
    .await
    .expect("pin plugin");

    // Clean check -> zero tampered plugins
    let clean = verify_pinned_disk_plugins(&pool, &plugins_dir).await;
    assert!(clean.is_empty());

    // Mutate plugin.wasm on disk -> detected and quarantined
    std::fs::write(
        plugins_dir.join("pinned_sample").join("plugin.wasm"),
        b"mutated",
    )
    .expect("corrupt wasm on disk");
    let tampered = verify_pinned_disk_plugins(&pool, &plugins_dir).await;
    assert_eq!(tampered.len(), 1);
    assert_eq!(tampered[0].0, "pinned_sample");

    let rec = InstalledPluginRepo::get(&pool, "pinned_sample")
        .await
        .expect("fetch rec")
        .expect("record exists");
    assert_eq!(rec.status, "quarantined");
}

#[test]
fn capability_diff_and_circuit_breaker_enforce_limits() {
    let diff_same = diff_capabilities(
        &["ui_slots".to_string()],
        &[],
        &["ui_slots".to_string()],
        &[],
    );
    assert!(!diff_same.requires_reapproval);

    let diff_escalated = diff_capabilities(
        &["ui_slots".to_string()],
        &[],
        &["ui_slots".to_string(), "http_outbound".to_string()],
        &["api.example.invalid".to_string()],
    );
    assert!(diff_escalated.requires_reapproval);
    assert_eq!(diff_escalated.added_capabilities, vec!["http_outbound"]);
    assert_eq!(diff_escalated.added_http_hosts, vec!["api.example.invalid"]);

    let breaker = WasmCircuitBreaker::default();
    assert!(!breaker.is_tripped());
    assert!(!breaker.record_failure(3, 60));
    assert!(!breaker.record_failure(3, 60));
    assert!(breaker.record_failure(3, 60));
    assert!(breaker.is_tripped());
}

#[tokio::test]
async fn extism_wasm_plugin_sanitizes_html_slot_output() {
    let wasm = compile_xss_slot_wasm();
    let manifest = minimal_manifest("xss_guard_wasm");
    let adapter =
        WasmPluginAdapter::from_wasm_bytes(manifest, &wasm, WasmLimitsConfig::default(), &[])
            .expect("load extism plugin");

    let ctx = SlotContext {
        viewer_id: None,
        board_id: None,
        topic_id: None,
        post_id: None,
        extra: json!({}),
    };

    let html = adapter
        .render_slot(UiSlot::BoardIndexPanel, &ctx)
        .await
        .expect("render_slot succeeds")
        .expect("render_slot returns Some");

    assert!(
        html.contains("<b>Safe</b>"),
        "expected sanitized <b>Safe</b>, got {html}"
    );
    assert!(
        !html.contains("<script>"),
        "XSS <script> must be stripped, got {html}"
    );
    assert!(
        !html.contains("alert(1)"),
        "script body must be stripped, got {html}"
    );
}
