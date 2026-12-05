# Boardwright — Phase 1–4 Implementation Plan (Core Product First)

This document translates the 8 technical specifications into an ordered, testable engineering execution plan built **Core Product First**: standalone Boardwright (validated against realistic synthetic scale via `boardwright dev seed`) ships before the SMF 2.0/2.1 migration suite.

---

## 1. Workspace Architecture & Crate Dependency DAG

```text
                       ┌──────────────┐
                       │    bw-cli    │
                       └──┬────┬────┬─┘
          ┌───────────────┘    │    └───────────────┐
          ▼                    ▼                    ▼
   ┌──────────────┐     ┌──────────────┐     ┌──────────────┐
   │bw-import-smf │     │    bw-web    │     │  bw-plugins  │
   └──────┬───────┘     └──┬─────┬─────┘     └──────┬───────┘
          │                │     │                  │
          ▼                │     ▼                  │
   ┌──────────────┐        │  ┌──────────────┐      │
   │  bw-import   │        │  │    bw-db     │      │
   └──────┬───────┘        │  └──────┬───────┘      │
          │                │         │              │
          └───────────┬────┴─────────┴──────────────┘
                      ▼
               ┌──────────────┐
               │   bw-core    │  (Zero HTTP / Zero SQL)
               └──────┬───────┘
                      ▼
               ┌──────────────┐
               │  bw-bbcode   │  (Standalone parser + sanitizer)
               └──────────────┘
```

### Staged Workspace Initialization
- **Phase 1 (`v0.1` Standalone Core Forum):** Initialize the 6 core product crates (`bw-bbcode`, `bw-core`, `bw-db`, `bw-plugins`, `bw-web`, `bw-cli`) so we ship a working, themeable PostgreSQL-backed forum immediately.
- **Phase 3 (`v0.8` Migration Suite):** Add `bw-import` and `bw-import-smf` cleanly on top of the proven core schema and `bw-bbcode` engine.

---

## 2. Standardized Rust Crate Stack & Workspace Lints

### 2.1 Curated `[workspace.dependencies]`

| Area | Crate(s) | Purpose |
|---|---|---|
| Async & HTTP | `tokio`, `axum`, `tower`, `tower-http` | Server runtime, routing, timeouts, compression, request IDs |
| Templates & Assets | `minijinja`, `include_dir`, `arc-swap` | Embedded + disk-inherited multi-theme SSR & hot-reload |
| Database | `sqlx` (`postgres`, `mysql` in Phase 3, `runtime-tokio`, `tls-rustls`, `chrono`, `ipnetwork` / `inet`) | Compile-time verified Postgres queries; read-only MySQL reader for Phase 3 |
| Content & Sanitization | `ammonia`, `pulldown-cmark` | Strict HTML allowlisting & GFM Markdown rendering |
| Auth & Crypto | `argon2`, `bcrypt`, `sha1`, `sha2`, `hmac`, `hex`, `subtle`, `zeroize`, `rand`, `totp-rs`, `chacha20poly1305`, `qrcode` | Argon2id + legacy verify/rehash, constant-time checks, AEAD TOTP, SVG QR, webhook HMAC |
| Media & Storage | `infer`, `image`, `object_store` or `aws-sdk-s3` (Phase 4) | Magic-byte MIME sniffing, EXIF strip, WebP/JPEG thumbnails, Phase 4 S3/R2 presign |
| Networking & Security | `ipnet`, `governor`, `reqwest` (rustls, custom DNS/IP SSRF connector) | Trusted-proxy CIDRs, rate limiting, SSRF-safe HTTP client |
| Third-Party WASM | `extism` (Phase 4) | Sandboxed drop-in third-party plugins (`./plugins/<id>/plugin.wasm`) |
| CLI, Config & Ops | `clap`, `serde`, `serde_json`, `toml`, `chrono`, `tracing`, `tracing-subscriber`, `thiserror`, `anyhow`, `rayon` | Unified CLI, typed config, JSON logs, parallel batch processing |

### 2.2 Workspace Lints (`Cargo.toml`)
- `[workspace.lints.rust]`: `unsafe_code = "forbid"` across every crate.
- `[workspace.lints.clippy]`: `all = "warn"`, `pedantic` selective checks, `unwrap_used = "deny"` in non-test library/binary code (`expect_used` allowed only for compile-time constants with clear invariants).

---

## 3. Phase 1 Vertical Slice Plan (`v0.1` — Standalone Core Forum)

**Goal:** A fast, themeable, interactive core forum backed by PostgreSQL, validated with live HTML/CSS prototypes and a synthetic `50k+`-post scale seeder.

- **`P1.1` Live HTML/CSS Theme Prototypes (3 Core Views):**
  - Build clickable static HTML/CSS prototypes of **Board Index**, **Board Topic List**, and **Topic / Post View** for `themes/default/` (Light/Dark) and `themes/retro-bbs/` (Amber CRT / Green Phosphor) using the exact `--bw-*` tokens and `macros/icons.html` icon layer.
  - Verify desktop (`>=1024px` left-column author pane) and mobile (`<768px` compact top bar) layouts directly in the browser before wiring Axum—turning directly into Phase 1 templates with zero throwaway work.
- **`P1.2` Cargo Workspace Bootstrap & `bw-core` / `bw-bbcode`:**
  - Initialize `Cargo.toml`, `rustfmt.toml`, `.gitignore`, and the 6 core crates (`bw-bbcode`, `bw-core`, `bw-db`, `bw-plugins`, `bw-web`, `bw-cli`).
  - Implement clean-room `bw-bbcode` (including `bbcode_tags` plugin registration hook, `ammonia` sanitization, `extract_plain_text`, and `CorpusDiagnostics`) + `pulldown-cmark` Markdown pipeline + XSS/DoS/`cargo-fuzz` test suite.
  - Implement core domain models, `BlobStore` trait, `BoardwrightPlugin` trait (with `permissions`, `before_post_create`, `before_user_register`, `bbcode_tags`, `job_handlers`, `templates`, `render_slot`), and `PermissionEvaluator` in `bw-core`.
- **`P1.3` `bw-db` Core Migrations, `LocalBlobStore` & Synthetic Scale Seeder:**
  - Write core PostgreSQL migrations (`0001_wave1_core_archive.sql` + core auth/read-state tables needed for Phase 1), `LocalBlobStore`, and `#[sqlx::test]` suite against `postgres:16-alpine`.
  - Implement `boardwright dev seed --posts 50000` (100% synthetic categories, boards, users, topics, Markdown/BBCode posts, and FTS vectors) to validate pagination, unread queries, and FTS latency at real scale from day one.
- **`P1.4` `bw-web` Core Server & Multi-Theme Engine:**
  - `site.base_path` router nesting, `url_for()`/`asset_url()`/`theme_asset_url()`, `ThemeRegistry` (`theme.toml` + `extends` inheritance + plugin template fallback + `ArcSwap` hot-reload + sandboxed asset serving), Cloudflare/trusted-proxy IP resolver, CSP/security headers, `/healthz` & `/readyz`, optional `static_cdn_url`.
- **`P1.5` Auth, Private-Forum Guard & Anti-Hammering:**
  - Argon2id login (`username` OR `email`), hashed DB sessions, dual CSRF (`_csrf` + `X-CSRF-Token`), TOTP 2FA (+ per-group `require_2fa`), 4 registration modes (`open`, `approval`, `invite_only`, `closed`) + anti-spam, 3-layer anti-login-hammering (`auth_lockouts` + bounded Argon2id semaphore), and 3-layer `PrivateForumGuard`.
- **`P1.6` Core Forum Views, Composer & Cutoff-Safe Unread:**
  - Board Index, Board View, Topic/Post View (lightbox, `post_revisions` + grace window), `/posts/{id}`, `/recent`, `/search` (permission-filtered PostgreSQL FTS), `/members`, `/users/{id}`, sandboxed `/attachments/{id}` (with `X-Accel-Redirect`), `/avatars/{id}`.
  - Composer (New Topic, Reply, Edit keeping `body_format`, Markdown/BBCode toggle, clipboard image paste + EXIF stripping + thumbnails, multi-quote, HTMX live preview, autosave `user_drafts`, `@mention` filtering).
  - Cutoff-safe unread engine (`3-tier GREATEST`, future-cutoff clamping, `/unread`, `/unread/replies`, `/topics/{id}/unread`, `POST /mark-read`).
- **`P1.7` Phase 1 Exit Gate:**
  - All `cargo test` & `#[sqlx::test]` checks pass, SSR `p95 < 20ms`, FTS `p95 < 80ms` on 50k+ seeded posts, private-forum & login-hammering tests pass.

---

## 4. Phase 2 Vertical Slice Plan (`v0.5` — Daily-Driver Public Beta)

**Goal:** Feature-complete community forum ready for live beta testing.

- **`P2.1` Threaded PMs, Polls & Rich Profiles:**
  - `pm_conversations` + `pm_participants` (`joined_at_pm_id` privacy fence, custom labels, cutoff unread, report PM), interactive poll voting, full `/settings/*`, rich profiles + custom profile fields.
- **`P2.2` Social & Discovery Polish:**
  - User Ignore (`user_ignores` 1-line stub + PM block + `data-quote-author` collapse), curated per-board Topic Prefixes, per-topic ignore/mute + `/watched`, RSS/Atom feeds + revocable `user_feed_tokens`, notifications bell.
- **`P2.3` Complete Moderation Suite:**
  - Inline lock, sticky, move, split, merge (`merged_topic` 301s), soft-delete/restore/Recycle Bin/hard-purge, `topic_reply_bans`, `/mod/approval`, `/mod/reports`, `/mod/warnings`, `/mod/bans`, revision diffs, and `/mod/audit`.
- **`P2.4` Essential Admin UI & Multi-Theme Admin:**
  - Settings, categories/boards, groups & permission matrix (+ plugin permissions + "Test Effective Permissions"), users/invites, custom fields/smileys, `/admin/themes` hot-reload & user/board theme switcher.
- **`P2.5` First-Party Plugins (`bw-embeds` & `bw-bookmarks`):**
  - SSRF-safe `bw-embeds` (`plg_embeds_cache`) and `bw-bookmarks` (`plg_bookmarks_items`, `post_action_bar`, owner `profile_tabs`).
- **`P2.6` Phase 2 Exit Gate:**
  - Complete beta security & permission audit across all interactive endpoints.

---

## 5. Phase 3 Vertical Slice Plan (`v0.8` — SMF Migration Suite)

**Goal:** Add `bw-import` and `bw-import-smf` on top of the proven Boardwright core so existing SMF 2.0/2.1 communities can audit, dry-run, import, and cut over cleanly.

- **`P3.1` `bw-import` Source-Agnostic Engine:**
  - Canonical IR structs, PostgreSQL `COPY`/batched loaders, ID preservation + `setval` sequence resets, `BlobStore` verbatim attachment ingestion, `--dry-run`, and Parity Verifier (`boardwright import verify`).
- **`P3.2` `bw-import-smf` Auditor + `bw-bbcode` Corpus CLI (`boardwright audit smf`):**
  - Read-only MySQL inspector (SMF 2.0/2.1 detection, 73-table + third-party mod table classification, health/CI collision checks, password hash counts, PHP/JSON `attachmentUploadDir` verifier, Rayon-parallel `bw-bbcode` corpus scan, non-PII JSON `schema_version = 1` & Markdown reports).
- **`P3.3` Full SMF 2.0 / 2.1 Importer (`boardwright import smf`) & Legacy Redirects:**
  - Column-level mappings (inverted `boards.count_posts`, transparent `smf_bcrypt`/`smf_sha1` verify-and-rehash, BCC-split PMs, `[ip_low, ip_high]` → CIDR bans, read state, polls, custom fields, reports, audit logs), legacy SMF URL redirect middleware, and `--delta` incremental cutover sync.
- **`P3.4` Phase 3 Exit Gate:**
  - Synthetic SMF 2.0 & 2.1 end-to-end import + parity tests pass; local read-only corpus audit & staging import rehearsal verified (reports strictly in `.local/`).

---

## 6. Phase 4 Vertical Slice Plan (`v1.0` — Production Ready)

**Goal:** Operational polish, background jobs, CDN/S3 offloading, and v1.0 security sign-off.

- **`P4.1` Background `jobs` Runtime & SMTP Mailer:**
  - `FOR UPDATE SKIP LOCKED` worker loop, stale-lock reaper, plugin `job_handlers()`, SMTP immediate & digest notification emails, scheduled pruning jobs.
- **`P4.2` `bw-activity`, Outgoing Webhooks & Finished `retro-bbs` Theme:**
  - `bw-activity` daily rollups + board-index sparkline, HMAC-SHA256 outgoing webhooks (`/admin/webhooks` + retry + SSRF guard), `bw-embeds` fallback cache polish, and complete starter `retro-bbs` theme.
- **`P4.3` Sandboxed Drop-In WASM Third-Party Plugins (`extism`):**
  - Implement `WasmPluginAdapter` wrapping `extism` with `plugin.toml` manifest parsing, capability/HTTP allowlist inspection & approval in `/admin/plugins`, `plg_kv_store`, host functions, memory/timeout limits, `ammonia` sanitization, and theme-overridable plugin templates.
- **`P4.4` S3/R2 `BlobStore` & Presigned CDN Offloading:**
  - `S3BlobStore` with short-lived (`<= 300s`) `presign_get` redirects preserving private-forum/restricted-board RBAC and download sandboxing.
- **`P4.5` Setup Wizard, Packaging & Observability:**
  - `boardwright setup`, `/admin/maintenance`, multi-stage `Dockerfile`, `docker-compose.yml`, Caddy/nginx/Cloudflare origin guides, and loopback Prometheus `/metrics`.
- **`P4.6` v1.0 Security Audit, Load Benchmark & Release Gate.**

---

## 7. Per-Slice Definition of Done

Every PR / vertical slice merged during Phases 1–4 must pass:
1. `cargo fmt --check`
2. `cargo clippy --all-targets -- -D warnings`
3. `cargo test` (pure unit tests + `#[sqlx::test]` integration tests where DB-touched)
4. Privacy & clean-room grep check confirming zero private identifiers, `.local/` content, or PHP lineage in tracked files.
5. Matching spec update in `docs/specs/` if any route, SQL column, or public contract changed.
