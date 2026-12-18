# Boardwright WASM Plugin SDK Guide

Boardwright supports drop-in third-party plugins compiled to **WebAssembly** and executed inside a sandboxed **Extism** runtime with strict memory/timeout budgets, capability approval, circuit-breaker isolation, and post-quantum signed `.bwp` packages.

---

## 1. Quick Start

```bash
# 1. Scaffold a new plugin (rust, js, or go)
boardwright plugin init hello_banner --lang rust

# 2. Compile plugin.wasm (Rust example)
cd hello_banner
cargo build --release --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/hello_banner.wasm plugin.wasm

# 3. Run inside the real Extism sandbox against synthetic forum payloads
boardwright plugin test .

# 4. Generate post-quantum signing keys (ML-DSA-87 + SLH-DSA-SHAKE-256f)
boardwright plugin keygen --out-dir ./keys --algo dual

# 5. Package and sign a .bwp bundle
boardwright plugin pack . \
  --out hello_banner-0.1.0.bwp \
  --mldsa87-key ./keys/mldsa87.key \
  --slhdsa256f-key ./keys/slhdsa256f.key

# 6. Verify the signed bundle
boardwright plugin verify hello_banner-0.1.0.bwp \
  --trusted-key "$(cat ./keys/mldsa87.pub)" \
  --trusted-key "$(cat ./keys/slhdsa256f.pub)" \
  --policy require_dual_pqc
```

---

## 2. Manifest (`plugin.toml`)

Inspect the authoritative JSON Schema anytime with `boardwright schema plugin`.

```toml
id = "hello_banner"
name = "Hello Banner"
version = "0.1.0"
author = "Forum Owner"
description = "Renders a custom banner on the board index"
api_compat = "1"
capabilities = ["ui.slots", "guard.post"]
http_allowlist = []

[[permissions]]
key = "plugin.hello_banner.use"
scope = "board"
description = "Allow members to interact with Hello Banner"
default_groups = ["Registered Members"]

[[settings_schema]]
key = "banner_text"
type = "string"
default = "Welcome!"
label = "Banner Text"
```

---

## 3. Exported Extism Hook Functions

All exported functions are optional—implement only the hooks your plugin needs. Inputs and outputs are UTF-8 strings (JSON or HTML):

| Exported Function | Input | Output |
|---|---|---|
| `bw_render_slot` | `{"slot": "<UiSlot>", "ctx": {viewer_id, board_id, topic_id, post_id, extra}}` | HTML string (sanitized by `ammonia`) or empty string |
| `bw_before_post_create` | `{"author_id": 2, "board_id": 1, "topic_id": 1, "subject": "...", "body_raw": "..."}` | `ModerationDecision` JSON |
| `bw_before_user_register` | `{"username": "...", "email": "...", "client_ip": "..."}` | `ModerationDecision` JSON |
| `bw_on_post_rendered` | Sanitized post HTML string | Transformed HTML string (re-sanitized by `ammonia`) |
| `bw_on_event` | `DomainEvent` JSON (`post_created`, `topic_created`, `topic_moved`, `user_registered`, `report_created`) | Ignored |

### `ModerationDecision` JSON

```json
{"decision": "allow"}
{"decision": "hold_for_approval", "reason": "Flagged for moderator review"}
{"decision": "reject", "user_message": "Post blocked by community rule."}
```

### Host Functions

- `extism:host/user` → `bw_log(ptr)`: Writes a structured `tracing::info!` log entry tagged with `plugin_id`.

---

## 4. Available `UiSlot` Values (11 Slots)

- `top_nav_items`
- `board_index_panel`
- `topic_header_actions`
- `post_author_meta`
- `post_action_bar`
- `composer_after_body`
- `profile_tabs`
- `admin_nav_items`
- `admin_settings_panel`
- `head_assets`
- `footer_slot`

---

## 5. Sandbox Guardrails

- **No WASI filesystem/env access:** Plugins execute with `with_wasi(false)`.
- **Strict HTML sanitization:** Every string returned by `bw_render_slot` or `bw_on_post_rendered` passes through Boardwright's `ammonia` HTML allowlist.
- **Explicit HTTP allowlist:** Outbound HTTP is disabled by default; only hostnames listed in `http_allowlist` and approved by an admin in `/admin/plugins` are permitted.
- **Tamper pinning & circuit breaker:** Installed bundles are pinned by aggregate SHA-256 in PostgreSQL; repeated runtime failures automatically trip the plugin's circuit breaker without taking down the forum.
