# 07 — Plugins, First-Party Extensions & Webhooks Specification

This specification defines Boardwright's v1.0 three-tier extensibility architecture: (1) the compile-time `BoardwrightPlugin` Rust trait system (`bw-core` → `bw-plugins`), (2) the drop-in sandboxed WASM third-party plugin runtime (`extism` + `plg_kv_store`, Phase 4 / `v1.0`), and (3) first-party plugins (`bw-embeds`, `bw-bookmarks`, `bw-activity`) plus signed outgoing webhooks.

---

## 1. Compile-Time Plugin Architecture (`bw-core` → `bw-plugins`)

In `v1.0`, Boardwright pairs **compile-time Rust trait plugins** (for first-party modules and zero-overhead native builds) with a **sandboxed drop-in WASM runtime** (Section 2) and **signed outgoing webhooks** (Section 4). Both native Rust plugins and WASM plugins implement the exact same `BoardwrightPlugin` trait.

### 1.1 `BoardwrightPlugin` Trait & `PluginRegistry`

```rust
pub struct PluginMetadata {
    pub id: &'static str,          // lowercase [a-z0-9_], e.g. "embeds", "bookmarks", "activity"
    pub name: &'static str,
    pub version: &'static str,
    pub description: &'static str,
    pub default_enabled: bool,
}

#[async_trait]
pub trait BoardwrightPlugin: Send + Sync {
    fn metadata(&self) -> PluginMetadata;

    /// Ordered SQL migrations owned strictly by this plugin (`plg_<id>_*` tables).
    fn migrations(&self) -> Vec<PluginMigration> { vec![] }

    /// Optional global or board-scoped RBAC permission keys declared by this plugin.
    fn permissions(&self) -> Vec<PluginPermissionDef> { vec![] }

    /// Optional custom BBCode tags registered into `bw-bbcode` (still `ammonia`-sanitized).
    fn bbcode_tags(&self) -> Vec<CustomBbcodeTag> { vec![] }

    /// Optional background job & recurring schedule handlers registered on `jobs`.
    fn job_handlers(&self) -> Vec<PluginJobHandler> { vec![] }

    /// Optional default MiniJinja templates under `plugins/<plugin_id>/*.html`
    /// (lowest fallback tier in `ThemeRegistry` so disk themes can override them).
    fn templates(&self) -> Vec<(&'static str, &'static str)> { vec![] }

    /// Optional HTTP routes mounted under `{base_path}/plugins/{plugin_id}/...`
    fn register_routes(&self, ctx: &PluginContext) -> Option<axum::Router<AppState>> { None }

    /// Pre-action moderation/anti-spam guard on post creation (`Allow`, `HoldForApproval`, `Reject`).
    async fn before_post_create(
        &self,
        _ctx: &PluginContext,
        _input: &PostGuardInput,
    ) -> Result<ModerationDecision, PluginError> {
        Ok(ModerationDecision::Allow)
    }

    /// Pre-action anti-spam/policy guard on registration (`Allow`, `HoldForApproval`, `Reject`).
    async fn before_user_register(
        &self,
        _ctx: &PluginContext,
        _input: &RegistrationGuardInput,
    ) -> Result<ModerationDecision, PluginError> {
        Ok(ModerationDecision::Allow)
    }

    /// Content transform invoked during rendering/caching (must be bounded & non-fatal).
    async fn on_post_rendered(
        &self,
        _ctx: &PluginContext,
        _post: &RenderPostContext,
        html: String,
    ) -> Result<String, PluginError> {
        Ok(html)
    }

    /// Async domain event hooks (enqueue heavy work into `jobs`; never block HTTP responses).
    async fn on_event(&self, _ctx: &PluginContext, _event: &DomainEvent) -> Result<(), PluginError> {
        Ok(())
    }

    /// Render HTML fragments for named UI slots via theme-aware MiniJinja partials.
    async fn render_slot(
        &self,
        _ctx: &PluginContext,
        _slot: UiSlot,
        _view: &SlotContext<'_>,
    ) -> Result<Option<String>, PluginError> {
        Ok(None)
    }
}
```

- **`PluginContext` Capabilities:** Provides controlled access to `PgPool`, `BlobStore`, `PermissionEvaluator`, `SettingsStore` (scoped read/write for `plugin.<id>.*` keys), `JobEnqueuer`, and `ThemeRenderer`.
- **Five Built-In Future-Proof Extension Points:**
  1. **Plugin-Declared RBAC Permissions (`permissions()`):** Plugins declare custom global or board-scoped permission keys (e.g., `bookmarks.use`, `reactions.add`, `calendar.create_event`) with default role grants. Because `global_permissions` and `board_permissions` store open `TEXT` keys, `PermissionEvaluator` and `/admin/permissions` expose them automatically with zero core schema changes.
  2. **Pre-Action Moderation & Anti-Spam Guards (`before_post_create`, `before_user_register`):** Return `ModerationDecision::Allow | HoldForApproval { reason } | Reject { user_message }`, allowing external anti-spam (StopForumSpam, Akismet, optional Turnstile/hCaptcha plugins), keyword filters, or custom signup policies without modifying core handlers.
  3. **Custom BBCode Tag Registration (`bbcode_tags()`):** Allows plugins (e.g., `[ansi]`, `[dice]`, `[embed]`) to register custom tags into `bw-bbcode`. All emitted HTML still passes through `ammonia`, guaranteeing zero plugin XSS regressions.
  4. **Background Job & Schedule Registration (`job_handlers()`):** Plugins register typed job kinds (`plugin.<id>.<job_name>`) and optional recurring intervals directly onto Boardwright's PostgreSQL `FOR UPDATE SKIP LOCKED` worker runtime.
  5. **WASM Adapter Parity:** Because plugin boundaries exchange typed JSON-serializable payloads (`DomainEvent`, `SlotContext`, `ModerationDecision`, `PluginJobPayload`), `WasmPluginAdapter` (`extism`, Phase 4 / `v1.0`) implements `BoardwrightPlugin` cleanly with zero special-casing in `bw-core`, `bw-db`, or `bw-web`.
- **Fault & Latency Isolation:**
  - `on_post_rendered` failures log a structured warning and gracefully fall back to the core `ammonia`-sanitized HTML—a plugin failure can never break viewing a post or topic.
  - Domain event hooks (`post.created`, `post.edited`, `topic.created`, `topic.moved`, `user.registered`, `report.created`) run asynchronously or enqueue `jobs` tasks so slow external I/O never stalls user requests.
- **Runtime Enable/Disable:** Controlled via `settings['plugin.<id>.enabled']` in `/admin/plugins` without recompiling Rust. Disabled plugins skip all hooks, emit nothing in UI slots, and return `404` on `/plugins/{id}/*`.

### 1.2 UI Injection Slots & Theme-Overridable Plugin Templates (`plugin_slot(name, ctx)`)
Templates invoke `{{ plugin_slot("slot_name", context) }}` at standardized extension points:

| Slot Name | Location | Example Consumer |
|---|---|---|
| `top_nav_items` | Global header navigation bar | Custom portal/gallery/calendar links |
| `board_index_panel` | Board index below categories / above Info Center | `bw-activity` |
| `topic_header_actions` | Topic header button cluster | Custom thread tools / threadmarks |
| `post_author_meta` | Left author pane / mobile author bar | Post-v1.0 karma/badges/status flairs |
| `post_action_bar` | Each post's footer action cluster | `bw-bookmarks` (post-v1.0 `bw-reactions`) |
| `composer_after_body` | Composer below main editor / above submit | Custom anti-spam widget or attachment helpers |
| `profile_tabs` | User profile tab bar & tab pane | `bw-bookmarks` (owner-only tab) |
| `admin_nav_items` | Admin sidebar navigation | Plugin settings / stats pages |
| `admin_settings_panel` | `/admin/plugins/{id}` configuration form | `bw-embeds`, `bw-activity` |
| `head_assets` | `<head>` stylesheet/meta slot | Plugin CSS using `--bw-*` tokens |
| `footer_slot` | Page footer utility area | Classic taglines / status footer |

- **Theme-Overridable Plugin Templates:** A plugin's default `templates()` (`plugins/<plugin_id>/*.html`) sit at the lowest fallback tier in `ThemeRegistry`. Any disk theme (such as `retro-bbs`) can override `themes/<theme_id>/templates/plugins/<plugin_id>/<partial>.html` to restyle plugin UI natively without touching Rust code.
- **Routes:** Mounted automatically under `{base_path}/plugins/{plugin_id}/*`, inheriting `PrivateForumGuard`, session extraction, CSRF middleware, rate limiting, and `Cache-Control: private` rules automatically.
- **Isolated Schema Ownership:**
  - Core `bw-db` manages `_sqlx_migrations`.
  - Plugins track migrations separately in `_plugin_migrations (plugin_id TEXT, version BIGINT, applied_at TIMESTAMPTZ, PRIMARY KEY (plugin_id, version))`.
  - Every plugin table **must** be prefixed `plg_<plugin_id>_*` (and must never alter core tables).

---

## 2. Drop-In Sandboxed Third-Party WASM Runtime (Phase 4 / `v1.0`)

Third-party developers can write plugins in **Rust, TypeScript/JS, Go, C#, Zig, or Python**, compile to WebAssembly, and distribute a self-contained folder that any self-hosted admin can drop into `./plugins/` and enable in `/admin/plugins` **without recompiling Boardwright or trusting raw PHP/native code**.

### 2.1 Bundle Layout & `plugin.toml` Manifest
Plugins live on disk under `{plugins.plugins_dir}/<plugin_id>/` (default `./plugins/<plugin_id>/`):

```text
plugins/
└── custom-dice/
    ├── plugin.toml          # Required manifest, capabilities & settings schema
    ├── plugin.wasm          # Extism-compatible WASM module
    ├── templates/           # Optional MiniJinja partials (overridable by themes!)
    └── assets/              # Optional CSS/JS served sandboxed at /plugins/<id>/assets/*
```

```toml
id = "custom_dice"
name = "Tabletop Dice Roller"
version = "1.0.0"
author = "Community Author"
description = "Adds [dice] BBCode tag and roll summary card"
api_compat = "1"

# Explicit least-privilege capabilities approved by the admin before enabling
capabilities = ["bbcode_tags", "kv_storage", "post_summary_read"]
http_allowlist = []          # Required if "http_allowlist" capability is declared

[[permissions]]
key = "custom_dice.roll"
scope = "board"
description = "Use [dice] tags in posts"
default_groups = ["Registered Members"]

[[settings_schema]]
key = "max_dice_count"
type = "integer"
default = 20
label = "Max dice per roll"
```

- **Safe-by-Default Activation:** Newly discovered disk plugins start **disabled** (`settings['plugin.<id>.enabled'] = false`). In `/admin/plugins`, an Admin inspects the declared `capabilities`, `http_allowlist`, and `permissions` before explicitly clicking **Enable**.

### 2.2 `WasmPluginAdapter` (`extism` / `wasmtime`) & Six-Boundary Sandboxing
- **`BoardwrightPlugin` Parity:** `WasmPluginAdapter` wraps each loaded `extism::Plugin` inside `BoardwrightPlugin`, so `bw-core` and `bw-web` treat native Rust plugins and third-party WASM plugins identically.
- **Six-Boundary Sandbox Model:**
  1. **Memory & Crash Isolation:** Isolated linear WASM memory (`16 MiB` default via `plugins.wasm_max_memory_mib`); a plugin panic/trap cannot inspect host memory (sessions, TOTP keys, DB pool) or crash the Boardwright process.
  2. **CPU / Execution Timeout:** Fuel/epoch interruption (`50 ms` for synchronous render hooks `render_slot`, `on_post_rendered`, `bbcode_tags`; `2000 ms` for async/moderation/job hooks `before_post_create`, `before_user_register`, `on_event`, `job_handlers`) kills runaway loops deterministically.
  3. **Zero Filesystem Access:** No WASI filesystem mounts or preopens; plugins cannot read `boardwright.toml`, `.local/`, secrets, or other plugins.
  4. **Zero Raw SQL Access:** Plugins cannot query `users`, `pm_messages`, or `sessions`; state persists strictly through plugin-isolated `plg_kv_store` and non-secret host summaries.
  5. **Zero Ambient Network:** Outbound `bw_http_request` succeeds only if `"http_allowlist"` is declared and admin-approved, target host matches `plugin.toml` `http_allowlist`, **and** the destination passes Boardwright's strict SSRF private-IP validator.
  6. **Frontend / XSS Boundary (`ammonia` + `frontend_js` Gate):** Every HTML string returned by `render_slot`, `on_post_rendered`, or `bbcode_tags` runs through `ammonia` (stripping `<script>` and inline event handlers). Because optional browser JS files in `assets/*.js` execute in the browser origin outside the server WASM sandbox, bundling custom JS requires declaring the explicit high-privilege **`frontend_js`** capability—prominently flagged in `/admin/plugins` and subject to mandatory manual code review in the future Community Center. (Most plugins use HTML + HTMX + CSS with zero custom JS.)

### 2.3 Scoped Storage (`plg_kv_store`) & Host Functions
Rather than giving third-party plugins raw SQL access, Boardwright provides a scoped PostgreSQL JSONB key-value store (`plg_kv_store`) where every row is keyed and isolated by `plugin_id`:

| Host Function | Required Capability | Purpose |
|---|---|---|
| `bw_kv_get`, `bw_kv_set`, `bw_kv_delete`, `bw_kv_list_prefix` | `kv_storage` | Read/write/query `plg_kv_store` scoped strictly to calling `plugin_id` |
| `bw_get_setting` | *(always allowed)* | Read `plugin.<id>.*` settings and safe site metadata (`site.name`, `base_path`) |
| `bw_get_post_summary`, `bw_get_user_summary` | `post_summary_read` / `user_summary_read` | Typed non-secret summaries (never password hashes, emails, or TOTP secrets) |
| `bw_has_permission` | *(always allowed)* | Delegate authorization checks to `bw-core::PermissionEvaluator` |
| `bw_enqueue_job` | `background_jobs` | Enqueue `plugin.<id>.<job_name>` jobs into PostgreSQL `jobs` |
| `bw_http_request` | `http_allowlist` | Allowlisted + SSRF-protected outbound HTTP fetch (`512 KiB` body cap) |
| `bw_log` | *(always allowed)* | Emit structured `tracing` logs tagged with `plugin_id` |

### 2.4 Signed `.bwp` Bundles, Trust Tiers & Disk Tamper Pinning
- **Portable `.bwp` Bundle Format:**
  - Standard `.zip`/tar-zst archive containing `plugin.toml`, `plugin.wasm`, optional `templates/` & `assets/`, a canonical `MANIFEST.sha256` (SHA-256 hash of every file in the bundle, including any templates or `assets/*.js`), and an optional `SIGNATURE.mldsa87` (NIST FIPS 204 ML-DSA-87 / CNSA 2.0 Level 5 post-quantum signature) over `MANIFEST.sha256`.
- **Three Explicit Trust Tiers (Displayed in `/admin/plugins` & CLI):**
  1. **`Verified (Official Center)`:** Valid FIPS 204 ML-DSA-87 signature under the pinned official Community Center signing key—verifies **100% offline** with zero phone-home.
  2. **`Author-Signed (Trusted Key)`:** Valid FIPS 204 ML-DSA-87 signature under an operator-pinned author/organization public key (`plugins.trusted_signing_keys`).
  3. **`Unsigned / Local`:** Blocked by default (`plugins.allow_unsigned = false`). Permitted only when `plugins.allow_unsigned = true` **and** explicitly acknowledged by an Admin during enablement (permanently badged `[Unverified]` in `/admin/plugins`).
- **Pin-on-Enable & Disk Tamper Detection (`installed_plugins`):**
  - Enabling a plugin pins its `bundle_sha256`, `approved_capabilities`, and `approved_http_allowlist` into PostgreSQL `installed_plugins`.
  - On server startup and theme/plugin reload, Boardwright recomputes the SHA-256 manifest of the plugin directory on disk. If `disk_sha256 != bundle_sha256` (tampered `.wasm`, template, or `assets/*.js` outside an authorized upgrade), Boardwright immediately transitions the plugin to `status = 'quarantined'`, refuses execution, writes an `audit_log` entry, and emits a `security.plugin_tampered` webhook/alert.

### 2.5 Safe Upgrades, Capability-Escalation Gate, Rollback & Lifecycle Hardening
- **Opt-In Registry Checks & Explicit Upgrades Only:** Boardwright never phones home silently and never auto-installs plugin updates in the background. When `plugins.registry_url` is configured, Admins can check for updates manually (or via `boardwright plugin check-updates`) and trigger upgrades explicitly.
- **Capability-Escalation Diff Gate:**
  - Before activating an upgraded version, Boardwright diffs `new.capabilities` (especially `frontend_js`, `http_allowlist`, `moderation_guards`) and `new.http_allowlist` against `installed_plugins.approved_*`.
  - If the new version requests **any new capability or HTTP domain**, activation pauses in `status = 'pending_reapproval'` and displays a side-by-side permission diff for Admin confirmation (blocking compromised-maintainer supply-chain escalation).
- **Anti-Downgrade, Atomic Swap & Automatic Rollback:**
  - Rejects unsigned or version-downgraded registry manifests; backs up the active bundle to `plugins/.rollback/<plugin_id>/<old_version>/`; stages and verifies signature + `MANIFEST.sha256`; swaps atomically; runs optional `on_upgrade(from_ver, to_ver)` migration/hook; and automatically rolls back to the backup if verification or `on_upgrade` fails.
- **Revoked Hash / Security Advisories:**
  - Signed registries can flag compromised `bundle_sha256` releases as revoked with an advisory URL. Matching installed plugins surface a prominent red Security Advisory banner in `/admin/plugins` (and auto-disable when `plugins.auto_disable_revoked = true`).
- **Per-Plugin Circuit Breaker:**
  - If a WASM plugin exceeds `plugins.circuit_breaker_failures` (`10`) traps or timeouts within `plugins.circuit_breaker_window_seconds` (`60s`), Boardwright trips its circuit breaker, pauses execution gracefully, and alerts Admins without impacting forum uptime.
- **Encrypted Plugin Secrets & Clean Uninstall:**
  - `type = "secret"` fields declared in `plugin.toml` are AEAD-encrypted at rest (using `security.plugin_secret_key` / `webhook_encryption_key` KDF) and readable via `bw_get_setting` strictly by that owning `plugin_id`.
  - `/admin/plugins` provides **Disable** (keep `plg_kv_store`), **Uninstall** (remove bundle, keep `plg_kv_store` for reinstall), and **Uninstall & Purge Data** (removes bundle + deletes `plg_kv_store` + `installed_plugins` rows).

### 2.6 Future Community Center ("Plugin Store") Requirements (Post-v1.0 Blueprint)
While the hosted Community Center portal is post-v1.0, its wire contract and trust model are defined now so `v1.0` clients verify bundles cleanly and future self-hosted or official stores drop right in:

- **Signed Static Registry Protocol (TUF-Inspired, Zero Lock-In):**
  - Any Community Center or private organization registry serves a static `registry.json` alongside a FIPS 204 ML-DSA-87 signature `registry.json.sig`:
    - `schema_version`, `generated_at`, `expires_at` (anti-freeze expiration window), `signing_key_id`.
    - `plugins[]`: `id`, `name`, `author`, `repository_url`, `license`, `latest_version`, and `releases[]` (`version`, `api_compat`, `min_boardwright_version`, `download_url`, `bundle_sha256`, `capabilities[]`, `http_allowlist[]`, `changelog`).
    - `revoked_hashes[]` & `advisories[]`: `bundle_sha256` (or `plugin_id + version_range`), `severity`, `summary`, `advisory_url`, `published_at`.
- **Community Center Portal & Review Governance Requirements:**
  1. **Publisher Identity & Key Management:** Verified author accounts with bound ML-DSA-87 publisher keys; two-tier Center signing architecture (offline root key + rotatable online release/registry subkeys).
  2. **Automated Submission Scanner:** Validates `.bwp` archive structure, `plugin.toml` schema, `MANIFEST.sha256` completeness, WASM binary size limits, and static WASM import inspection (rejecting disallowed WASI imports at submission time).
  3. **Tiered Human Security Review:** Plugins requesting zero network/JS (`kv_storage`, `bbcode_tags`, pure HTML/HTMX slots) fast-track after automated checks; any plugin requesting **`frontend_js`**, **`http_allowlist`**, or **`moderation_guards`** enters a mandatory human code-review queue before receiving the `Verified (Official Center)` signature.
  4. **Reproducible Source & Transparency:** Submission metadata records source repository URL, commit/tag, SPDX license, declared capabilities, and changelog so community reviewers and admins can audit what they install.
  5. **Advisory & Rapid Revocation Workflow:** Security response workflow enabling rapid revocation of compromised hashes into `registry.json` (`revoked_hashes`) without waiting for Boardwright core releases.

---

## 3. First-Party Built-In Plugins (Dogfooding the v1 API)

### 3.1 `bw-embeds` — Safe Rich Media & Link Cards (Phase 2 / Polish Phase 4)
Converts standalone-line URLs (or explicit `[url]` links on their own paragraph) into clean, responsive, dark-mode- and `retro-bbs`-friendly embed cards without loading third-party tracking scripts.

- **Supported Providers (Allowlisted, Configurable):**
  - **YouTube (`youtube.com`, `youtu.be`):** Renders a privacy-enhanced click-to-load card (`youtube-nocookie.com`) showing thumbnail/title placeholder and loading the `<iframe>` only on explicit click (matching `frame-src https://www.youtube-nocookie.com`).
  - **Social / X / Mastodon / Bluesky / GitHub / Generic OpenGraph:** Extracts safe metadata via structured oEmbed or OpenGraph (`og:title`, `og:description`, `og:image`, `og:site_name`) into a self-contained `.bw-embed-card` HTML card styled via `--bw-*` tokens—**never** injecting external `<script src=".../widgets.js">`.
  - **Fallback Card Cache (`plg_embeds_cache`):**
    ```sql
    CREATE TABLE plg_embeds_cache (
        url_hash      BYTEA PRIMARY KEY, -- SHA-256(canonical_url)
        canonical_url TEXT NOT NULL,
        provider      TEXT NOT NULL,
        title         TEXT NOT NULL DEFAULT '',
        description   TEXT NOT NULL DEFAULT '',
        author_name   TEXT NOT NULL DEFAULT '',
        thumbnail_key TEXT,              -- Optional locally cached thumbnail via BlobStore
        card_json     JSONB NOT NULL DEFAULT '{}'::jsonb,
        status        TEXT NOT NULL CHECK (status IN ('ok', 'failed', 'blocked')),
        fetched_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        expires_at    TIMESTAMPTZ NOT NULL
    );
    ```
- **Strict SSRF Defense on Server-Side Metadata Fetches:**
  1. Only allow `https://` URLs (and `http://` only if explicitly enabled). Reject URLs with embedded credentials (`user:pass@`).
  2. Resolve DNS explicitly before opening TCP and verify **every** returned IP address (IPv4 & IPv6) is globally routable—reject loopback (`127.0.0.0/8`, `::1`), RFC 1918 (`10/8`, `172.16/12`, `192.168/16`), link-local / cloud metadata (`169.254.0.0/16`, `fe80::/10`), IPv6 ULA (`fc00::/7`), CGNAT (`100.64.0.0/10`), and multicast/unspecified ranges. Connect directly to the validated IP (preventing DNS rebinding).
  3. Re-validate every HTTP redirect hop (`max 3` redirects).
  4. Enforce `3s` connect timeout, `5s` total timeout, `512 KiB` response body cap, and `ammonia` sanitization on all extracted metadata fields.
  5. Cache failures negatively (`status = 'failed'`, short TTL `15 min`) so broken links don't trigger repeated outbound fetches.
- **Privacy Mode Rule:** When `allow_guest_access = false`, admins can disable outbound link-metadata fetching entirely (`plugin.embeds.fetch_metadata = false`, rendering safe static provider cards like YouTube click-to-load without outbound origin requests).

### 3.2 `bw-bookmarks` — Personal Post Bookmarks (Phase 2)
- **Schema (`plg_bookmarks_items`):**
  ```sql
  CREATE TABLE plg_bookmarks_items (
      user_id    BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
      post_id    BIGINT NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
      note       TEXT NOT NULL DEFAULT '',
      created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
      PRIMARY KEY (user_id, post_id)
  );
  CREATE INDEX idx_plg_bookmarks_user ON plg_bookmarks_items (user_id, created_at DESC);
  ```
- **Behavior:**
  - `post_action_bar` slot renders an HTMX toggle button (`Bookmark` / `Bookmarked`) with optional short personal note.
  - `profile_tabs` slot renders `Bookmarks` strictly for the profile owner (`viewer.id == profile.id`) alongside `/plugins/bookmarks`.
  - Queries **always** join `posts` + `topics` and re-filter against the viewer's current `board.view` permissions + `deleted_at IS NULL` so if a user later loses access to a board, bookmarked posts from that board automatically disappear.

### 3.3 `bw-activity` — Board Activity & Historical Analytics (Phase 4)
- **Schema (`plg_activity_daily`):**
  ```sql
  CREATE TABLE plg_activity_daily (
      day                DATE NOT NULL,
      board_id           BIGINT NOT NULL DEFAULT 0, -- 0 = forum-wide aggregate; >0 = board ID
      posts_count        INTEGER NOT NULL DEFAULT 0,
      topics_count       INTEGER NOT NULL DEFAULT 0,
      active_users_count INTEGER NOT NULL DEFAULT 0,
      new_users_count    INTEGER NOT NULL DEFAULT 0,
      PRIMARY KEY (day, board_id)
  );
  ```
- **Behavior:**
  - Nightly/hourly background job (`activity.rollup`) aggregates daily counts; `bw-import-smf` optionally imports SMF `log_activity` history into `board_id = 0` and backfills per-board historical rollups from `posts.created_at`.
  - `board_index_panel` renders a compact activity summary + pure server-rendered inline `<svg>` / CSS sparkline (zero external JS charting CDNs) strictly filtered to boards the viewer has `board.view` for.
  - `/plugins/activity` provides monthly/yearly posting trends and accessible top-board breakdowns (hidden from guests when `allow_guest_access = false` or `hide_stats_from_guests = true`).

### 3.4 Post-v1.0 Hook Readiness (`bw-reactions`)
Post-v1.0 `bw-reactions` plugs into the exact same `post_action_bar` slot, `plg_reactions_*` tables, and `on_event` notifications—requiring **zero** changes to core `posts` or `topics` tables.

---

## 4. Outgoing Signed Webhooks & Event Bus (Phase 4)

Webhooks let communities integrate Discord/Matrix bots, external moderation pipelines, or archival triggers in any language without recompiling Rust.

### 4.1 Supported Event Catalog

| Event Key | Trigger | Included `data` Summary |
|---|---|---|
| `post.created` | Visible post published | `post_id`, `topic_id`, `board_id`, `author_id`, `author_name`, `url` (respecting privacy flags) |
| `post.deleted` | Post soft-deleted or purged | `post_id`, `topic_id`, `board_id`, `moderator_id` |
| `topic.created` | New topic published | `topic_id`, `board_id`, `title`, `prefix`, `author_id`, `url` |
| `topic.moved` | Topic moved between boards | `topic_id`, `from_board_id`, `to_board_id`, `moderator_id` |
| `user.registered` | New user activated/pending | `user_id`, `username`, `status` |
| `report.created` | New post/PM report filed | `report_id`, `target_type`, `board_id`, `reporter_id` |
| `warning.issued` | Moderator issues warning | `warning_id`, `user_id`, `points`, `issuer_id` |
| `ban.created` | New ban created | `ban_id`, `scope`, `expires_at` |
| `security.login_spray` | Layer C login spray threshold hit | `target_account_hint`, `distinct_ip_count`, `cooldown_seconds` |
| `security.plugin_tampered` | Disk plugin SHA-256 differs from pinned `installed_plugins` hash | `plugin_id`, `expected_sha256`, `observed_sha256`, `quarantined` |

### 4.2 Canonical Payload Envelope & HMAC-SHA256 Signing

Every delivery sends `POST` with `Content-Type: application/json`, `User-Agent: Boardwright-Webhooks/1.0`, and:
- `X-Boardwright-Event`: e.g. `topic.created`
- `X-Boardwright-Delivery`: UUIDv4 delivery ID
- `X-Boardwright-Timestamp`: Unix epoch seconds (string)
- `X-Boardwright-Signature-256`: `sha256=<lowercase_hex(HMAC_SHA256(secret, "{timestamp}.{raw_json_body}"))>`

```json
{
  "id": "550e8400-e29b-41d4-a716-446655440000",
  "event": "topic.created",
  "occurred_at": "2026-12-05T14:30:00Z",
  "forum": { "name": "Boardwright Forum", "url": "https://forum.example.com" },
  "data": { "topic_id": 1234, "board_id": 5, "title": "Welcome" }
}
```

- Receivers verify the HMAC signature against `"{timestamp}.{raw_body}"` and reject timestamps older than `5 minutes` to defeat replay attacks.
- Webhook secrets are encrypted at rest in `webhooks.secret_encrypted` using `security.webhook_encryption_key`.

### 4.3 Delivery Queue, SSRF Safety & Admin Tooling
- **Async via `jobs`:** Domain mutations enqueue `webhook.deliver` jobs; HTTP dispatch never blocks user requests.
- **SSRF Guard:** Blocks private/loopback/link-local IPs identically to `bw-embeds` by default, with an explicit config override `webhooks.allow_private_targets = false` (set `true` only if an operator intentionally bridges to a local bot container on a trusted LAN/Docker network).
- **Retry Schedule:** Up to `5` attempts (`30s`, `2m`, `10m`, `30m`, `1h`) on non-`2xx` responses or network timeouts (`5s` request timeout), recording status/HTTP code in `webhook_deliveries`.
- **Admin UI (`/admin/webhooks`):** Create/edit webhook endpoints, filter subscribed `events[]`, trigger a signed `webhook.ping` test delivery, rotate secrets, and inspect recent delivery logs.
