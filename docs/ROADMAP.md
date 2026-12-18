# Boardwright — Roadmap & Level of Effort (LOE)

Boardwright is structured as a **side-project-friendly, wave-based OSS roadmap**. Rather than disappearing into an 18-month dark tunnel before shipping anything, every wave delivers an independently useful, verifiable release.

---

## 1. Realistic Level of Effort (LOE)

Estimates below assume **1 experienced engineer** (AI-assisted vs. traditional full-time equivalent) building a production-grade forum capable of migrating a multi-year, hundreds-of-thousands-of-posts SMF community.

| Workstream | Key Scope | AI-Assisted (FT equiv) | Traditional (FT equiv) | Risk |
|---|---|---:|---:|---|
| **0. Audit CLI & BBCode Spike** | `bw-import-smf` audit, `bw-bbcode` corpus test, Postgres schema spike | 1–2 wks | 2–4 wks | Low |
| **1. Core Domain, DB, Auth & RBAC** | Postgres + `sqlx`, Argon2id + SMF bcrypt/SHA-1 upgrade, sessions, CSRF, 2FA, groups, board perms, bans | 3–4 wks | 6–8 wks | Medium |
| **2. SMF Importer Engine** | Wave 1 + Wave 2 tables across SMF 2.0/2.1, attachment pipeline, dry-run & parity verification, delta sync | 3–5 wks | 6–10 wks | **High** |
| **3. BBCode / Rendering & Embeds** | Clean-room `bw-bbcode`, `ammonia`, Markdown support, `bw-embeds` fallback cache | 2–4 wks | 5–8 wks | **High** |
| **4. Core Forum UI (SSR + HTMX)** | Board index, topic list, numbered pagination, composer + drafts + preview + multi-quote, lightbox, PMs, polls, alerts, Light/Dark responsive theme | 5–8 wks | 12–16 wks | Medium |
| **5. Unread Engine, Search & Mod Tools** | Cutoff-safe unread engine, PG FTS permission-filtered search, move/split/merge/lock/sticky/soft-delete/reports/warnings/audit log | 3–4 wks | 6–10 wks | **High** |
| **6. Admin UI, Jobs & Ops** | Admin panel, SMTP queue + digests, `bw-activity`, legacy redirects, Docker Compose, observability | 3–4 wks | 6–8 wks | Medium |
| **7. Plugin Traits, WASM Runtime & Webhooks** | `BoardwrightPlugin` registry, `extism` WASM sandbox + `plg_kv_store`, signed webhooks | 2–4 wks | 5–7 wks | Medium |
| **8. Security, Beta & Release** | XSS/CSRF/IDOR/SSRF audit, load tests, staging migration rehearsal, docs | 2–3 wks | 4–6 wks | Medium |
| **Total — Single-Backend v1.0** | **PostgreSQL-only, compile-time plugins + webhooks** | **~6–9 months** | **~12–18 months** | — |

> **Side-project calendar translation (10–15 hrs/week, AI-assisted):** Expect **~12–18 calendar months** to reach v1.0 — with public OSS milestones shipping along the way starting in Month 1.

---

## 2. Phase Plan (Core Product First)

Boardwright builds the **standalone core forum first** (validated against realistic synthetic scale via `boardwright dev seed`) and layers the SMF 2.0/2.1 migration suite on top of a clean, source-agnostic core.

### Phase 1 (`v0.1`): Standalone Core Forum
**Goal:** A fast, self-hostable, themeable interactive forum backed by PostgreSQL, validated with live theme prototypes and synthetic scale data.

- **Scope:**
  - Live HTML/CSS theme prototypes (`themes/default/` Light/Dark + `themes/retro-bbs/` Amber/Green) for Board Index, Board View, and Topic/Post View.
  - Core PostgreSQL schema (`bw-db`), `LocalBlobStore`, and `boardwright dev seed` synthetic scale seeder (`50k+` posts).
  - Clean-room `bw-bbcode` + `pulldown-cmark` + `ammonia` HTML sanitizer + FTS plaintext extraction.
  - Multi-theme SSR browsing (`site.base_path` support), `/recent`, attachments + lightbox, and permission-filtered PostgreSQL FTS `/search`.
  - Auth & security core: Argon2id, hashed DB sessions, CSRF, TOTP 2FA (+ per-group `require_2fa`), 4 registration modes + invite codes, `PrivateForumGuard` (`allow_guest_access = false`), Cloudflare/trusted-proxy IP resolution, and 3-layer anti-login-hammering (`auth_lockouts`).
  - Composer & authoring: Markdown + optional BBCode toggle, clipboard image paste + EXIF strip/thumbnails, multi-quote, HTMX live preview, drafts, `post_revisions`.
  - Cutoff-safe unread engine (`/unread`, `/unread/replies`, `/topics/{id}/unread`, `POST /mark-read`).

### Phase 2 (`v0.5`): Daily-Driver Public Beta
**Goal:** Feature-complete daily-driver community forum ready for live beta testing.

- **Scope:**
  - Threaded Private Messages (`joined_at_pm_id` privacy fences, custom labels), interactive polls, rich profiles + custom fields, `/settings/*`.
  - User Ignore (post stub + PM block + quote collapse), curated per-board Topic Prefixes, per-topic ignore/mute, RSS/Atom + revocable private feed tokens.
  - Complete moderation suite: lock, sticky, move, split, merge, soft-delete/restore/Recycle Bin/hard-purge, `topic_reply_bans`, approval queue, reports, warnings, bans, audit log.
  - Essential admin UI + `/admin/themes` hot-reload & user/board theme switcher.
  - First-party plugins: `bw-embeds` (SSRF-safe) and `bw-bookmarks`.

### Phase 3 (`v0.8`): Migration Suite (`bw-import` + `bw-import-smf`)
**Goal:** Auditable, repeatable, dry-runnable migration from SMF 2.0 and 2.1 into a working Boardwright instance.

**`boardwright audit smf` CLI Specification:**
- **Inputs:**
  - `--mysql-url <DSN>` (read-only connection to source SMF DB or staging copy) and `--prefix <smf_>`
  - Optional `--attachments-dir <PATH>` (supports `<id>=<path>` overrides)
  - Optional `--output-md <FILE>` and `--output-json <FILE>`
- **Checks Performed (strictly read-only, non-PII):**
  1. **Version & Schema Detection:** Detect SMF 2.0 vs. 2.1, charset/collation, table list, and flag any non-stock third-party mod tables.
  2. **Scale & Health Metrics:** Member, category, board, topic, post, PM, poll, ban, and attachment counts; oldest/newest post dates; orphan & CI collision checks.
  3. **Password Hash Audit:** Breakdown of `bcrypt` (`$2y$`) vs. legacy `sha1` vs. empty/unknown hashes (no secrets printed — counts only).
  4. **Attachment Integrity Check:** Verify upload directory resolution, count present vs. missing files on disk, thumbnail linkage, total disk size.
  5. **BBCode Corpus Audit (`bw-bbcode`):** Stream all posts through `bw-bbcode`; emit tag frequency histogram, list of unknown/custom BBCode tags, unclosed/malformed nesting counts, and HTML entity stats.
- **Importer & Cutover Scope:**
  - Generic `bw-import` IR + `bw-import-smf` full SMF 2.0/2.1 import (users, transparent `smf_bcrypt`/`smf_sha1` verify-and-rehash on login, boards with inverted `count_posts`, topics/posts preserving `smf_bbcode`, attachments, polls, BCC-split PMs, permissions, bans, read state, drafts, audit logs).
  - `--dry-run`, Post-Import Parity Verifier, SMF legacy URL redirect middleware (`?topic=X.msgY`, `?board=X.0`, `?action=dlattach`, `?action=profile`), and `--delta` incremental cutover sync.

### Phase 4 (`v1.0`): Production Ready
**Goal:** Operational polish, background jobs, CDN/S3 offloading, and security hardening for production communities.

- **Scope:**
  - Complete admin panel + diagnostic views (`/admin/maintenance`).
  - Background `jobs` runner (`FOR UPDATE SKIP LOCKED`): SMTP mail queue, notification emails, digests, periodic pruning.
  - `bw-activity` plugin (board-index activity panel + historical board/forum stats).
  - Stabilized v1 `BoardwrightPlugin` trait API + **sandboxed drop-in WASM third-party plugins (`extism` + `./plugins/<id>/plugin.toml` + `plg_kv_store`)** + HMAC-SHA256 signed outgoing webhooks.
  - S3/R2 `BlobStore` + short-lived `presign_get` RBAC-preserving CDN offloading.
  - Official `Dockerfile` + `docker-compose.yml` + `boardwright setup` wizard + Caddy/nginx/Cloudflare origin guides.
  - Security audit (XSS, CSRF, IDOR, SSRF, upload MIME/path validation, anti-hammering flood tests) and load benchmarks.

---

### Phase 5 (`v1.1` — Beyond Classic Forum) — Complete
Detailed specification in [docs/specs/V1_1_BEYOND_CLASSIC.md](specs/V1_1_BEYOND_CLASSIC.md).

- **Wave 1 (Complete):**
  - Threadmarks + Reader Mode + Thread Gallery + In-Thread Search / OP-Only Author Filter.
  - Server-saved cross-device Drafts + Highlight-to-Quote + Cross-Page Multi-Quote + Paste-to-Upload with lossless EXIF/GPS metadata stripping.
  - Wiki-grade RBAC-filtered Internal Backlinks ("Mentioned In...") + Per-Board Accepted Solution (Q&A / Solved) mode.
  - Self-hosted Passkeys / WebAuthn (pure Rust, ES256/ES384/RS256), Per-Topic Slow Mode, and `boardwright archive export` static HTML "Time Capsule".
- **Wave 2 (Complete):**
  - Optional SSE (`GET /events/stream`) non-intrusive live reply banners & unread alert badge updates.
  - `bw-reactions` first-party plugin + Custom Smiley Pack `.zip` Manager.
  - Zero-config Command Palette (`Ctrl+K` / `/`) & `j`/`k` post navigation (`GET /api/palette`).
  - New-Member Probation (`security.probation_post_threshold` / `probation_block_links`), Private Staff Notes (`staff_notes`), and Self-Serve "Download My Data" async ZIP export.

### Phase 6 (`v1.2` — Ecosystem, Federation & Importers) — Complete
Detailed specification in [docs/specs/V1_2_ECOSYSTEM.md](specs/V1_2_ECOSYSTEM.md).

- **Signed Community Center Static Plugin Registry:** Post-quantum dual-family signed (`ML-DSA-87` + `SLH-DSA-SHAKE-256f`) static `index.json` catalog, SHA-512/SHA-256 pinned `.bwp` verification, CLI (`boardwright plugin registry-build` / `registry-verify`), and `/admin/plugins` one-click installer (disabled until explicit capability approval).
- **Opt-In ActivityPub Federation Bridge:** WebFinger (`/.well-known/webfinger`), NodeInfo 2.1 (`/.well-known/nodeinfo`), per-board `Group` & site `Application` Actors (P-256 SPKI PEM encrypted at rest with `v2:` Dual-AEAD Cascade + ML-DSA-87 PQ `assertionMethod`), public outbox & `Note` objects, SHA-256 `Digest` + HTTP `Signature` inbox (`Follow`/`Undo`), async `"ap.deliver"` worker fanout, strictly disabled by default and hard-blocked in Private Forum Mode or restricted boards.
- **Clean-Room `bw-import-phpbb` Adapter:** Read-only phpBB 3.x MySQL auditor (`boardwright audit phpbb`), clean-room phpBB 3.2/3.3 s9e XML & 3.0/3.1 UID BBCode normalizer, `$argon2id$` / `$2y$` password mapping, and `bw-import` IR migration loader (`boardwright import phpbb`).

### Phase 7 (`v1.3` — Federation Safety, MyBB Importer, Tags & `@mention` Autocomplete) — Complete
- **ActivityPub Defederation & Remote Replies:** Domain blocklist (`ap_domain_blocks`, `suspend`/`silence` with subdomain matching and immediate follower purge), opt-in moderated federated `Create(Note)` remote replies (`ap_remote_posts` idempotency, `ammonia` HTML sanitization, strict private-board ignore), and `/admin/settings` management UI.
- **Clean-Room `bw-import-mybb` Adapter:** Read-only MyBB 1.8 MySQL auditor (`boardwright audit mybb`), MyCode quote normalizer, and `bw-import` IR migration loader (`boardwright import mybb`).
- **Optional Topic Tags & `@mention` Autocomplete:** Up to 5 optional tags per topic (`topic_tags`, `topic_tag_links`, RBAC-filtered `GET /tags/{slug}`), plus authenticated `GET /api/users/suggest` progressive-enhancement `@mention` dropdown in composers.

### Phase 8 (`v1.4` — Power-User Search, External Search Engine, Discourse/XenForo Importers & Ops Tools) — Complete
- **Structured Power-User Search & Optional Meilisearch Backend:** `bw-core::search` operator parser (`author:`, `board:`, `tag:`, `is:solved`, `has:attachment`, `in:title`, `after:`, `before:`), RBAC-preserving PostgreSQL FTS + opt-in `Meilisearch` HTTP adapter (`search_backend.rs` with `board_id IN [...]` filter & transparent PG fallback, async `"search.upsert_post"` worker sync, and `boardwright maintain reindex-search`).
- **Complete 5-Platform Clean-Room Importer Suite:** Added `bw-import-discourse` (PostgreSQL, preserving Markdown verbatim) and `bw-import-xenforo` (MySQL, `$2y$` bcrypt extraction & `[QUOTE]`/`[USER]` normalization) alongside `bw-import-smf`, `bw-import-phpbb`, and `bw-import-mybb` (`boardwright audit/import {smf,phpbb,mybb,discourse,xenforo}`).
- **Community & Moderation Ops Polish:** User Saved Searches (`saved_searches`), Global & Per-Board Scheduled Announcements (`/admin/announcements`), Per-Board Starter Topic Templates (`boards.topic_template`), and Scheduled Topic Auto-Lock (`topics.auto_lock_at` enforced by background worker).

### Phase 9 (`v1.5` — Release Readiness, Admin/Theme Parity, CI/CD & Release Build) — Complete
- **Admin UI & Theme Parity:** Unified 11-section [admin_nav.html](../themes/default/partials/admin_nav.html) partial across admin pages, per-board Starter Topic Template editor in `/admin/boards`, `/admin/announcements` in Command Palette, and matching CRT/phosphor styling in [retro-bbs/assets/theme.css](../themes/retro-bbs/assets/theme.css) for v1.1–v1.4 components.
- **CI/CD & Production Ops:** Added [.github/workflows/ci.yml](../.github/workflows/ci.yml) (privacy check, `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, full Postgres 17 workspace test suite, and `--release` CLI build), upgraded [docker-compose.yml](../docker-compose.yml) to Postgres 17 + optional `--profile meilisearch`, and refreshed [README.md](../README.md).
- **Full Verification:** Complete 12-crate workspace unit & integration test sweep passed with 0 failures and 0 warnings, and optimized `--release` `boardwright` binary built and smoke-tested.

### Phase 10 (`v1.5.9` — Admin Control Tower, Streaming Media & Embeds v3, SEO/Pages/Emoji/PMs/Share, OIDC, Threadiverse Federation & Opt-In Plugin Ecosystem) — Complete
Detailed specifications in [docs/specs/V1_5_BETA_POLISH.md](specs/V1_5_BETA_POLISH.md) (`BP-045`–`BP-062`) and [docs/specs/PLUGIN_IDEAS.md](specs/PLUGIN_IDEAS.md) (`PLG-001`–`PLG-006`).

- **Core Polish (`BP-045`–`BP-062`):** Unified admin navigation & complete CRUD, Maintenance Mode `503` gate, Q&A anti-spam + email-domain blocklist, Control Tower & `FOR UPDATE SKIP LOCKED` `scheduled_tasks`, storage CLI/presign parity, zero-full-RAM `get_range` streaming + zero-FFmpeg video posters + FLAC/AAC, Privacy-First Rich Embeds v3 + legacy media BBCode normalization, RBAC-safe SEO, Custom Markdown Pages & Nav Editor, zero-CDN Unicode Emoji Picker, PM attachments/Star/Pin/Lock/Leave, Share popover with Web Share API, opt-in generic OIDC/OAuth2 login, `FEP-1b12` / `FEP-7888` Threadiverse alignment, and allowlisted Subscribed Federated Boards.
- **Opt-In First-Party Plugins (`PLG-001`–`PLG-006`, disabled by default):** `rss_importer`, `bluesky_crosspost`, `classifieds`, `downloads`, `gallery`, and `sponsors` surfaced in `/admin/plugins` and `/admin/features` with `default` + `retro-bbs` parity.
