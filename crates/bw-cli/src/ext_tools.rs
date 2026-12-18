//! Developer & owner ergonomics commands (`BP-040` / `BP-041` / `BP-042`):
//! - `boardwright plugin init` / `pack` / `test`
//! - `boardwright theme init` / `validate`

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context as _, Result, bail};
use bw_core::plugin::{
    BoardwrightPlugin as _, DomainEvent, PostGuardInput, RegistrationGuardInput, SlotContext,
    UiSlot,
};
use bw_core::types::{BoardId, PostId, TopicId, UserId};
use bw_plugins::wasm::{
    PluginManifest, WasmLimitsConfig, WasmPluginAdapter, pack_bwp_bundle, read_bwp_for_local_test,
    validate_plugin_manifest,
};
use bw_web::themes::{EMBEDDED_DEFAULT_THEME, ThemeManifest, ThemeRegistry};
use bw_web::url::AppUrl;

fn is_valid_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && id
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn is_valid_slug_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && id
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn title_case_id(id: &str) -> String {
    id.split(['-', '_'])
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Scaffolds a starter WASM plugin directory with `plugin.toml`, language source, and `AGENTS.md`.
pub fn cmd_plugin_init(id: &str, out_dir: &Path, lang: &str) -> Result<()> {
    if !is_valid_plugin_id(id) {
        bail!(
            "invalid plugin id '{id}': must match ^[a-z0-9_]+$ (1..48 lowercase ASCII letters, digits, or '_')"
        );
    }
    let norm_lang = lang.trim().to_ascii_lowercase();
    if !matches!(norm_lang.as_str(), "rust" | "js" | "go") {
        bail!("unsupported --lang '{lang}': expected 'rust', 'js', or 'go'");
    }

    let target_dir = out_dir.join(id);
    if target_dir.exists() {
        bail!("target directory '{}' already exists", target_dir.display());
    }
    std::fs::create_dir_all(&target_dir)
        .with_context(|| format!("create {}", target_dir.display()))?;

    let display_name = title_case_id(id);
    let manifest_toml = format!(
        r#"id = "{id}"
name = "{display_name}"
version = "0.1.0"
author = "Forum Owner"
description = "Starter Boardwright sandboxed WASM plugin"
api_compat = "1"
capabilities = ["ui.slots", "guard.post"]
http_allowlist = []

[[settings_schema]]
key = "banner_text"
type = "string"
default = "Hello from {display_name}!"
label = "Banner Text"
"#
    );
    std::fs::write(target_dir.join("plugin.toml"), manifest_toml)?;

    match norm_lang.as_str() {
        "rust" => {
            std::fs::create_dir_all(target_dir.join("src"))?;
            let cargo_toml = format!(
                r#"[package]
name = "{id}"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
extism-pdk = "1"
serde = {{ version = "1", features = ["derive"] }}
serde_json = "1"
"#
            );
            let lib_rs = r#"use extism_pdk::*;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct SlotInput {
    slot: String,
    #[allow(dead_code)]
    ctx: serde_json::Value,
}

#[derive(Deserialize)]
struct PostGuardInput {
    subject: String,
    body_raw: String,
}

#[derive(Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
enum ModerationDecision {
    Allow,
    HoldForApproval { reason: String },
    Reject { user_message: String },
}

#[plugin_fn]
pub fn bw_render_slot(input: String) -> FnResult<String> {
    let parsed: SlotInput = serde_json::from_str(&input)?;
    if parsed.slot == "board_index_panel" {
        return Ok("<section class=\"bw-panel\"><strong>Starter Plugin Active</strong></section>".to_string());
    }
    Ok(String::new())
}

#[plugin_fn]
pub fn bw_before_post_create(input: String) -> FnResult<String> {
    let parsed: PostGuardInput = serde_json::from_str(&input)?;
    let decision = if parsed.body_raw.contains("FORBIDDEN_TEST_TOKEN")
        || parsed.subject.contains("FORBIDDEN_TEST_TOKEN")
    {
        ModerationDecision::Reject {
            user_message: "Post blocked by starter plugin rule.".to_string(),
        }
    } else {
        ModerationDecision::Allow
    };
    Ok(serde_json::to_string(&decision)?)
}
"#;
            std::fs::write(target_dir.join("Cargo.toml"), cargo_toml)?;
            std::fs::write(target_dir.join("src").join("lib.rs"), lib_rs)?;
        }
        "js" => {
            let index_js = r#"// Build with Extism js-pdk (`extism-js index.js -o plugin.wasm`)
function bw_render_slot() {
  const payload = JSON.parse(Host.inputString());
  if (payload.slot === "board_index_panel") {
    Host.outputString('<section class="bw-panel"><strong>Starter JS Plugin Active</strong></section>');
    return 0;
  }
  Host.outputString("");
  return 0;
}

function bw_before_post_create() {
  const input = JSON.parse(Host.inputString());
  if ((input.body_raw || "").includes("FORBIDDEN_TEST_TOKEN")) {
    Host.outputString(JSON.stringify({
      decision: "reject",
      user_message: "Post blocked by starter plugin rule."
    }));
    return 0;
  }
  Host.outputString(JSON.stringify({ decision: "allow" }));
  return 0;
}

module.exports = { bw_render_slot, bw_before_post_create };
"#;
            std::fs::write(target_dir.join("index.js"), index_js)?;
        }
        "go" => {
            let main_go = r#"// Build with TinyGo: `tinygo build -o plugin.wasm -target wasi main.go`
package main

import (
	"encoding/json"
	"strings"

	"github.com/extism/go-pdk"
)

type slotInput struct {
	Slot string `json:"slot"`
}

type postGuardInput struct {
	Subject string `json:"subject"`
	BodyRaw string `json:"body_raw"`
}

//export bw_render_slot
func bw_render_slot() int32 {
	var in slotInput
	if err := json.Unmarshal(pdk.Input(), &in); err == nil && in.Slot == "board_index_panel" {
		pdk.OutputString(`<section class="bw-panel"><strong>Starter Go Plugin Active</strong></section>`)
		return 0
	}
	pdk.OutputString("")
	return 0
}

//export bw_before_post_create
func bw_before_post_create() int32 {
	var in postGuardInput
	_ = json.Unmarshal(pdk.Input(), &in)
	if strings.Contains(in.BodyRaw, "FORBIDDEN_TEST_TOKEN") {
		pdk.OutputString(`{"decision":"reject","user_message":"Post blocked by starter plugin rule."}`)
		return 0
	}
	pdk.OutputString(`{"decision":"allow"}`)
	return 0
}

func main() {}
"#;
            std::fs::write(target_dir.join("main.go"), main_go)?;
        }
        _ => unreachable!(),
    }

    let build_hint = match norm_lang.as_str() {
        "rust" => {
            "cargo build --release --target wasm32-unknown-unknown\ncp target/wasm32-unknown-unknown/release/*.wasm plugin.wasm"
        }
        "js" => "extism-js index.js -o plugin.wasm",
        "go" => "tinygo build -o plugin.wasm -target wasi main.go",
        _ => "",
    };

    let agents_md = format!(
        r#"# {display_name} — Boardwright WASM Plugin Guidelines

This directory was scaffolded by `boardwright plugin init {id} --lang {norm_lang}`.

## Sandbox & Security Contract
- Output HTML from `bw_render_slot` and `bw_on_post_rendered` is always sanitized by Boardwright's server-side `ammonia` allowlist. Never rely on inline `<script>` tags or third-party CDNs.
- Outbound network access is blocked unless domains are declared in `plugin.toml` (`http_allowlist`) and approved by an admin.
- Keep `api_compat = "1"` and valid capabilities in `plugin.toml`.

## Exported Extism Hook Functions (All Optional)
- `bw_render_slot(json)` — Input: `{{"slot": "<UiSlot>", "ctx": {{...}}}}`. Output: HTML snippet string (or empty string).
- `bw_before_post_create(json)` — Input: `PostGuardInput`. Output: `{{"decision":"allow"}}` | `{{"decision":"hold_for_approval","reason":"..."}}` | `{{"decision":"reject","user_message":"..."}}`.
- `bw_before_user_register(json)` — Input: `RegistrationGuardInput`. Output: `ModerationDecision` JSON.
- `bw_on_post_rendered(html)` — Input/Output: HTML string.
- `bw_on_event(json)` — Input: `DomainEvent` JSON.

## Local Build, Test & Package Loop
```bash
# 1. Build plugin.wasm
{build_hint}

# 2. Test inside the real Extism sandbox
boardwright plugin test .

# 3. Package and optionally post-quantum sign a .bwp bundle
boardwright plugin pack . --out {id}-0.1.0.bwp
# With signing keys from `boardwright plugin keygen`:
# boardwright plugin pack . --out {id}-0.1.0.bwp --mldsa87-key ./mldsa87.key --slhdsa256f-key ./slhdsa256f.key

# 4. Inspect authoritative manifest schema
boardwright schema plugin
```
"#
    );
    std::fs::write(target_dir.join("AGENTS.md"), agents_md)?;

    println!(
        "Scaffolded Boardwright WASM plugin '{id}' ({norm_lang}) at {}",
        target_dir.display()
    );
    println!("  - plugin.toml");
    println!("  - AGENTS.md");
    println!(
        "Next steps: build plugin.wasm, then run `boardwright plugin test {}` and `boardwright plugin pack {}`.",
        target_dir.display(),
        target_dir.display()
    );
    Ok(())
}

/// Packages a plugin directory into a `.bwp` bundle with deterministic `MANIFEST.sha256` and optional PQ signatures.
pub fn cmd_plugin_pack(
    dir: &Path,
    out: Option<&Path>,
    mldsa87_key: Option<&Path>,
    slhdsa256f_key: Option<&Path>,
) -> Result<()> {
    let mldsa_hex = match mldsa87_key {
        Some(p) => Some(
            std::fs::read_to_string(p)
                .with_context(|| format!("read ML-DSA-87 secret key '{}'", p.display()))?,
        ),
        None => None,
    };
    let slhdsa_hex = match slhdsa256f_key {
        Some(p) => Some(
            std::fs::read_to_string(p)
                .with_context(|| format!("read SLH-DSA-SHAKE-256f secret key '{}'", p.display()))?,
        ),
        None => None,
    };

    let manifest_raw = std::fs::read_to_string(dir.join("plugin.toml"))
        .with_context(|| format!("read {}/plugin.toml", dir.display()))?;
    let manifest: PluginManifest = toml::from_str(&manifest_raw).context("parse plugin.toml")?;
    validate_plugin_manifest(&manifest).map_err(|e| anyhow::anyhow!("{e}"))?;

    let out_path: PathBuf = match out {
        Some(p) => p.to_path_buf(),
        None => PathBuf::from(format!("{}-{}.bwp", manifest.id, manifest.version)),
    };

    let summary = pack_bwp_bundle(dir, &out_path, mldsa_hex.as_deref(), slhdsa_hex.as_deref())
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    println!(
        "Packed plugin '{}' v{} -> {}",
        summary.manifest.id,
        summary.manifest.version,
        summary.out_path.display()
    );
    println!("  Files included: {}", summary.file_count);
    println!("  Bundle SHA-256: {}", hex::encode(&summary.bundle_sha256));
    if summary.signed_algorithms.is_empty() {
        println!("  Signatures:     none (unsigned local bundle)");
    } else {
        println!("  Signatures:     {}", summary.signed_algorithms.join(", "));
    }
    Ok(())
}

/// Runs a WASM plugin (directory or `.bwp` bundle) inside the real Extism sandbox against synthetic test inputs.
pub async fn cmd_plugin_test(target: &Path, hook: &str) -> Result<()> {
    let norm_hook = hook.trim().to_ascii_lowercase();
    if !matches!(
        norm_hook.as_str(),
        "all"
            | "render_slot"
            | "before_post_create"
            | "before_user_register"
            | "on_post_rendered"
            | "on_event"
    ) {
        bail!(
            "invalid --hook '{hook}': expected all|render_slot|before_post_create|before_user_register|on_post_rendered|on_event"
        );
    }

    let (manifest, wasm_bytes) = if target.is_dir() {
        let toml_str = std::fs::read_to_string(target.join("plugin.toml"))
            .with_context(|| format!("read {}/plugin.toml", target.display()))?;
        let manifest: PluginManifest = toml::from_str(&toml_str).context("parse plugin.toml")?;
        validate_plugin_manifest(&manifest).map_err(|e| anyhow::anyhow!("{e}"))?;
        let wasm = std::fs::read(target.join("plugin.wasm"))
            .with_context(|| format!("read {}/plugin.wasm", target.display()))?;
        (manifest, wasm)
    } else {
        read_bwp_for_local_test(target).map_err(|e| anyhow::anyhow!("{e}"))?
    };

    let started = Instant::now();
    let adapter = WasmPluginAdapter::from_wasm_bytes(
        manifest.clone(),
        &wasm_bytes,
        WasmLimitsConfig::default(),
        &manifest.http_allowlist,
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    let init_ms = started.elapsed().as_millis();

    println!(
        "Loaded plugin '{}' v{} in {}ms (capabilities: [{}], http_allowlist: [{}])",
        manifest.id,
        manifest.version,
        init_ms,
        manifest.capabilities.join(", "),
        manifest.http_allowlist.join(", ")
    );

    if matches!(norm_hook.as_str(), "all" | "render_slot") {
        let t0 = Instant::now();
        let ctx = SlotContext {
            viewer_id: Some(UserId(1)),
            board_id: Some(BoardId(1)),
            topic_id: Some(TopicId(1)),
            post_id: Some(PostId(1)),
            extra: serde_json::json!({"synthetic": true}),
        };
        let rendered = adapter
            .render_slot(UiSlot::BoardIndexPanel, &ctx)
            .await
            .map_err(|e| anyhow::anyhow!("render_slot failed: {e}"))?;
        println!(
            "  [OK] render_slot(board_index_panel) ({}ms): {}",
            t0.elapsed().as_millis(),
            rendered.as_deref().unwrap_or("<empty>")
        );
    }

    if matches!(norm_hook.as_str(), "all" | "before_post_create") {
        let t0 = Instant::now();
        let input = PostGuardInput {
            author_id: UserId(2),
            board_id: BoardId(1),
            topic_id: Some(TopicId(1)),
            subject: "Synthetic test topic".to_string(),
            body_raw: "Hello from Boardwright sandbox test harness.".to_string(),
        };
        let decision = adapter
            .before_post_create(&input)
            .await
            .map_err(|e| anyhow::anyhow!("before_post_create failed: {e}"))?;
        println!(
            "  [OK] before_post_create ({}ms): {:?}",
            t0.elapsed().as_millis(),
            decision
        );
    }

    if matches!(norm_hook.as_str(), "all" | "before_user_register") {
        let t0 = Instant::now();
        let input = RegistrationGuardInput {
            username: "synthetic_user".to_string(),
            email: "synthetic@example.invalid".to_string(),
            client_ip: Some("203.0.113.10".to_string()),
        };
        let decision = adapter
            .before_user_register(&input)
            .await
            .map_err(|e| anyhow::anyhow!("before_user_register failed: {e}"))?;
        println!(
            "  [OK] before_user_register ({}ms): {:?}",
            t0.elapsed().as_millis(),
            decision
        );
    }

    if matches!(norm_hook.as_str(), "all" | "on_post_rendered") {
        let t0 = Instant::now();
        let sample = "<p>Synthetic post body</p>".to_string();
        let html = adapter
            .on_post_rendered(sample)
            .await
            .map_err(|e| anyhow::anyhow!("on_post_rendered failed: {e}"))?;
        println!(
            "  [OK] on_post_rendered ({}ms): {}",
            t0.elapsed().as_millis(),
            html
        );
    }

    if matches!(norm_hook.as_str(), "all" | "on_event") {
        let t0 = Instant::now();
        let ev = DomainEvent::PostCreated {
            post_id: PostId(10),
            topic_id: TopicId(1),
            board_id: BoardId(1),
            author_id: Some(UserId(2)),
        };
        adapter
            .on_event(&ev)
            .await
            .map_err(|e| anyhow::anyhow!("on_event failed: {e}"))?;
        println!(
            "  [OK] on_event(post_created) ({}ms)",
            t0.elapsed().as_millis()
        );
    }

    println!("Sandbox test passed with 0 errors.");
    Ok(())
}

/// Scaffolds a disk-overridable child theme with `theme.toml`, `assets/theme.css`, and `AGENTS.md`.
pub fn cmd_theme_init(id: &str, out_dir: &Path, extends: &str) -> Result<()> {
    if !is_valid_slug_id(id) || id == "default" {
        bail!(
            "invalid theme id '{id}': use 1..48 lowercase ASCII letters, digits, '-' or '_' (and not 'default')"
        );
    }
    if !is_valid_slug_id(extends) {
        bail!("invalid --extends parent theme id '{extends}'");
    }

    let target_dir = out_dir.join(id);
    if target_dir.exists() {
        bail!("target directory '{}' already exists", target_dir.display());
    }
    std::fs::create_dir_all(target_dir.join("assets"))
        .with_context(|| format!("create {}/assets", target_dir.display()))?;

    let display_name = title_case_id(id);
    let theme_toml = format!(
        r#"id = "{id}"
name = "{display_name}"
version = "0.1.0"
author = "Forum Owner"
description = "Custom child theme extending {extends}"
extends = "{extends}"
engine_compat = "1"

color_schemes = ["midnight", "light", "dark"]
default_color_scheme = "midnight"

[assets]
stylesheets = ["assets/theme.css"]
scripts = []
"#
    );
    let theme_css = format!(
        r#"/* ==========================================================================
   {display_name} (`{id}`) — Child Theme Token Overrides
   Zero external fonts or CDN dependencies.
   ========================================================================== */

:root,
html[data-color-scheme="light"] {{
  --bw-accent: #1d5fb8;
  --bw-accent-hover: #174b93;
  --bw-bg-header: #1e3a5f;
}}

html[data-color-scheme="midnight"],
html[data-color-scheme="dark"] {{
  --bw-accent: #63a4ff;
  --bw-accent-hover: #89baff;
}}
"#
    );
    let agents_md = format!(
        r#"# {display_name} — Boardwright Theme Guidelines

This theme was scaffolded by `boardwright theme init {id} --extends {extends}`.

## Rules & Contracts
- **Zero third-party CDNs:** Never load external `<script>`, `<link>`, `@import`, or remote fonts from CDNs. Bundle all CSS/SVG/images locally under `assets/`.
- **Prefer CSS tokens first:** Override `--bw-*` semantic custom properties in `assets/theme.css` before copying HTML templates.
- **Preserve `data-bw-*` hooks:** If you override any MiniJinja template under `pages/` or `partials/`, keep all `data-bw-*` attributes from `themes/default/` intact so progressive-enhancement JS continues working.
- **Admin isolation:** `/admin/*` always renders with the built-in `default` theme so theme edits cannot lock out administrators.

## Local Validation Loop
```bash
boardwright theme validate .
boardwright schema theme
```
"#
    );

    std::fs::write(target_dir.join("theme.toml"), theme_toml)?;
    std::fs::write(target_dir.join("assets").join("theme.css"), theme_css)?;
    std::fs::write(target_dir.join("AGENTS.md"), agents_md)?;

    println!(
        "Scaffolded Boardwright theme '{id}' (extends '{extends}') at {}",
        target_dir.display()
    );
    println!("  - theme.toml");
    println!("  - assets/theme.css");
    println!("  - AGENTS.md");
    println!(
        "Validate anytime with `boardwright theme validate {}`.",
        target_dir.display()
    );
    Ok(())
}

/// Validates a theme directory: manifest, inheritance, MiniJinja compilation, zero-CDN check, and `data-bw-*` hook parity.
pub fn cmd_theme_validate(dir: &Path, themes_dir: Option<&Path>) -> Result<()> {
    let manifest_path = dir.join("theme.toml");
    if !manifest_path.is_file() {
        bail!("missing theme.toml in '{}'", dir.display());
    }
    let raw = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("read {}", manifest_path.display()))?;
    let manifest: ThemeManifest = toml::from_str(&raw).context("parse theme.toml")?;

    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    if !is_valid_slug_id(&manifest.id) {
        errors.push(format!("invalid theme id '{}'", manifest.id));
    }
    if manifest.engine_compat != "1" {
        errors.push(format!(
            "unsupported engine_compat '{}' (expected '1')",
            manifest.engine_compat
        ));
    }
    if manifest.color_schemes.is_empty() {
        errors.push("color_schemes must contain at least one scheme".to_string());
    } else if !manifest
        .color_schemes
        .iter()
        .any(|s| s == &manifest.default_color_scheme)
    {
        errors.push(format!(
            "default_color_scheme '{}' is not listed in color_schemes",
            manifest.default_color_scheme
        ));
    }

    if let Some(dir_name) = dir.file_name().and_then(|s| s.to_str())
        && dir_name != manifest.id
    {
        warnings.push(format!(
            "directory name '{dir_name}' differs from manifest id '{}' (ThemeRegistry expects themes/{}/)",
            manifest.id, manifest.id
        ));
    }

    // Verify declared local assets exist and stay inside theme directory
    for asset in manifest
        .assets
        .stylesheets
        .iter()
        .chain(manifest.assets.scripts.iter())
    {
        if asset.starts_with("http://") || asset.starts_with("https://") || asset.starts_with("//")
        {
            errors.push(format!(
                "external CDN asset '{asset}' is forbidden; vendor assets locally"
            ));
            continue;
        }
        if asset.contains("..") || asset.starts_with('/') {
            errors.push(format!("unsafe asset path '{asset}'"));
            continue;
        }
        if !dir.join(asset).is_file() {
            errors.push(format!(
                "declared asset '{asset}' does not exist in theme dir"
            ));
        }
    }

    // Scan HTML templates and CSS files for external CDNs, compile MiniJinja, and check data-bw-* hooks
    let mut html_files = Vec::new();
    let mut css_files = Vec::new();
    collect_theme_files(dir, dir, &mut html_files, &mut css_files)?;

    for (rel, content) in &css_files {
        for finding in find_external_cdn_refs_css(content) {
            errors.push(format!(
                "{rel}: external URL '{finding}' violates zero-CDN policy"
            ));
        }
    }

    let mut env = minijinja::Environment::new();
    for (rel, content) in &html_files {
        if let Err(e) = env.add_template_owned(rel.clone(), content.clone()) {
            errors.push(format!("{rel}: MiniJinja syntax error: {e}"));
        }
        for finding in find_external_cdn_refs_html(content) {
            errors.push(format!(
                "{rel}: external CDN reference '{finding}' violates zero-CDN policy"
            ));
        }
        if let Some(default_file) = EMBEDDED_DEFAULT_THEME.get_file(rel)
            && let Some(default_src) = default_file.contents_utf8()
        {
            let expected_hooks = extract_data_bw_hooks(default_src);
            let actual_hooks = extract_data_bw_hooks(content);
            let missing: Vec<&String> = expected_hooks.difference(&actual_hooks).collect();
            if !missing.is_empty() {
                warnings.push(format!(
                    "{rel}: override omits default data-bw-* hook(s): {}",
                    missing
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
    }

    // Full ThemeRegistry compile check when directory name matches manifest id
    let registry_root = themes_dir
        .map(Path::to_path_buf)
        .or_else(|| dir.parent().map(Path::to_path_buf));
    if let Some(root) = registry_root
        && root.join(&manifest.id).is_dir()
    {
        let urls = Arc::new(
            AppUrl::from_config("http://127.0.0.1:8080", "/", "", "")
                .map_err(|e| anyhow::anyhow!("{e}"))?,
        );
        if let Err(e) = ThemeRegistry::load(Some(&root), urls, std::collections::HashMap::new()) {
            errors.push(format!("ThemeRegistry compile failed: {e}"));
        }
    }

    println!(
        "Theme validation for '{}' v{} ({} template(s), {} stylesheet(s)):",
        manifest.id,
        manifest.version,
        html_files.len(),
        css_files.len()
    );
    for w in &warnings {
        println!("  [WARN]  {w}");
    }
    for e in &errors {
        println!("  [ERROR] {e}");
    }

    if !errors.is_empty() {
        bail!("theme validation failed with {} error(s)", errors.len());
    }
    println!("Theme validation passed ({} warning(s)).", warnings.len());
    Ok(())
}

fn collect_theme_files(
    root: &Path,
    cur: &Path,
    html_out: &mut Vec<(String, String)>,
    css_out: &mut Vec<(String, String)>,
) -> Result<()> {
    for entry in std::fs::read_dir(cur).with_context(|| format!("read {}", cur.display()))? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if name.starts_with('.') {
                continue;
            }
            collect_theme_files(root, &path, html_out, css_out)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)?
                .to_string_lossy()
                .replace('\\', "/");
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if ext == "html" {
                let text = std::fs::read_to_string(&path)
                    .with_context(|| format!("read {}", path.display()))?;
                html_out.push((rel, text));
            } else if ext == "css" {
                let text = std::fs::read_to_string(&path)
                    .with_context(|| format!("read {}", path.display()))?;
                css_out.push((rel, text));
            }
        }
    }
    Ok(())
}

fn extract_data_bw_hooks(html: &str) -> BTreeSet<String> {
    let mut hooks = BTreeSet::new();
    let bytes = html.as_bytes();
    let mut i = 0usize;
    while i + 8 < bytes.len() {
        if &bytes[i..i + 8] == b"data-bw-" {
            let mut end = i + 8;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'-' || bytes[end] == b'_')
            {
                end += 1;
            }
            if let Ok(s) = std::str::from_utf8(&bytes[i..end]) {
                hooks.insert(s.to_string());
            }
            i = end;
        } else {
            i += 1;
        }
    }
    hooks
}

fn find_external_cdn_refs_html(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = html.to_ascii_lowercase();
    for needle in ["<script", "<link"] {
        let mut start = 0usize;
        while let Some(pos) = lower[start..].find(needle) {
            let abs = start + pos;
            let end = lower[abs..].find('>').map_or(lower.len(), |e| abs + e);
            let tag = &lower[abs..end];
            if let Some(u) = extract_external_url_in_attr(tag) {
                out.push(u);
            }
            start = end.saturating_add(1).min(lower.len());
        }
    }
    out
}

fn extract_external_url_in_attr(tag: &str) -> Option<String> {
    for attr in ["src=", "href="] {
        if let Some(idx) = tag.find(attr) {
            let rest = tag[idx + attr.len()..].trim_start();
            let quote = rest.bytes().next();
            let val = match quote {
                Some(b'"') => rest[1..].split('"').next().unwrap_or(""),
                Some(b'\'') => rest[1..].split('\'').next().unwrap_or(""),
                _ => rest.split_whitespace().next().unwrap_or(""),
            };
            if val.starts_with("http://") || val.starts_with("https://") || val.starts_with("//") {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn find_external_cdn_refs_css(css: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in css.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if (lower.starts_with("@import") || lower.contains("url("))
            && (lower.contains("http://") || lower.contains("https://"))
        {
            out.push(trimmed.chars().take(120).collect());
        }
    }
    out
}
