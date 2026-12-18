# Boardwright Specifications

This directory holds the implementation-ready technical and product specifications for Boardwright. All core domain models, SQL contracts, security invariants, UX behaviors, and Wave 0–3 deliverables are specified here before writing production Rust code.

---

## Specification Index

| # | Document | Status | Scope |
|---|---|---|---|
| 01 | [UX_AND_FEATURES.md](UX_AND_FEATURES.md) | `Draft` | Product behavior, page-by-page UX, canonical URLs, subpath routing, SMF redirects, theme & HTMX contract |
| 02 | [AUTH_AND_RBAC.md](AUTH_AND_RBAC.md) | `Draft` | Authentication, Argon2id + legacy SMF verify/rehash, TOTP 2FA, registration modes, RBAC matrix, private-forum isolation, CSRF & rate limiting |
| 03 | [DATABASE_SCHEMA.md](DATABASE_SCHEMA.md) | `Draft` | PostgreSQL 15+ DDL, constraints, `ON DELETE` rules, indexes, denormalized counters, FTS `tsvector`, soft-delete & `jobs` queue |
| 04 | [CONTENT_AND_BBCODE.md](CONTENT_AND_BBCODE.md) | `Draft` | Clean-room `bw-bbcode` tag/attribute catalog, malformed-nesting recovery, Markdown pipeline, `ammonia` allowlist, attachments & avatars |
| 05 | [READ_STATE.md](READ_STATE.md) | `Draft` | Cutoff-safe unread engine (`cutoff_post_id`), jump-to-first-unread, `/unread`, `/unread/replies`, move/split/merge/soft-delete edge cases |
| 06 | [SMF_MIGRATION_SPEC.md](SMF_MIGRATION_SPEC.md) | `Draft` | Wave 0 `boardwright audit smf` CLI contract, JSON/Markdown report schemas, Wave 1–3 column mappings, parity checks & delta cutover |
| 07 | [PLUGINS_AND_WEBHOOKS.md](PLUGINS_AND_WEBHOOKS.md) | `Draft` | `BoardwrightPlugin` Rust traits, UI/route/migration hooks, `bw-embeds`, `bw-bookmarks`, `bw-activity`, and HMAC-SHA256 webhooks |
| 08 | [OPS_AND_CONFIG.md](OPS_AND_CONFIG.md) | `Draft` | `boardwright.toml` & env config, reverse-proxy/subpath setup, `boardwright setup`, Docker deployment, health/metrics & test strategy |
| 09 | [V1_5_BETA_POLISH.md](V1_5_BETA_POLISH.md) | `Active` | Post-v1.5 beta polish master spec, approved release batches, triaged ideas backlog, and acceptance criteria |
| 10 | [PLUGIN_IDEAS.md](PLUGIN_IDEAS.md) | `Active` | Optional out-of-core plugin ecosystem backlog (`.bwp` WASM & opt-in first-party Rust plugins) |

---

## Execution Plan

| Document | Status | Scope |
|---|---|---|
| [IMPLEMENTATION_PLAN.md](IMPLEMENTATION_PLAN.md) | `Draft` | Crate dependency DAG, pinned Rust dependencies, Phase 1–4 (Core Product First) vertical slices, HTML/CSS prototypes, and exit gates |

---

## Locked Foundational Decisions

These cross-cutting decisions are locked across all specifications to prevent mid-build architecture drift:

| Area | Decision | Rationale & Impact |
|---|---|---|
| **Deployment Path** | First-class configurable `site.base_path` (default `/`, e.g., `/forum`) plus optional `site.legacy_base_paths` | Supports subpath communities natively via Axum router nesting, MiniJinja `url_for()` / `asset_url()` helpers, scoped cookie paths, and seamless legacy URL redirects even after a path move |
| **Composer & Content Formats** | Per-post `body_format` (`markdown` \| `smf_bbcode`); site-configurable default (`markdown`) with optional composer format toggle; editing legacy `smf_bbcode` posts keeps `smf_bbcode` | Preserves historical BBCode verbatim without lossy conversion; supports longtime BBCode users while letting new posts use Markdown; quote/multi-quote emits consistent attributed quotes across mixed threads |
| **Private Messages (PMs)** | Threaded conversations (`pm_conversations` + `pm_participants` + `pm_messages`) mapped from SMF `id_pm_head`, with custom labels and cutoff-safe unread tracking; complex `pm_rules` deferred | Modern readable PM threads with strict per-message privacy: newly added participants get `joined_at_pm_id` visibility fences, and imported SMF threads split whenever recipient sets/BCC diverge |
| **Registration Modes** | Four built-in modes: `open` (optional email verification + lightweight built-in anti-spam), `approval`, `invite_only` (`invite_codes` with inviter audit trail), and `closed` (+ admin Create User) | Covers public, vetted, private invite-only, and closed/archived communities without external CAPTCHA dependencies in core |
| **Deletion & Edit History** | Soft-delete in place (`deleted_at`, `deleted_by`, `delete_reason`) with moderator stub + Restore + admin hard-purge + optional Recycle Bin board; append-only `post_revisions` from v1.0 with silent-edit grace window | Prevents accidental data loss, preserves moderation accountability, supports stealth-edit audits, and keeps topic/board counters accurate |
| **Canonical URLs** | ID + optional slug (`/topics/{id}-{slug}`, `/boards/{id}-{slug}`), ID-authoritative with `301` redirect on missing/stale slug, plus `/posts/{id}` permalinks | Human-readable URLs that never break when a title is edited; deterministic permalink resolution |
| **Post Layout** | Classic left-column author pane (`~170px`) on desktop, collapsing into a compact top author bar on mobile (`<768px`) | Preserves classic bulletin-board scannability on desktop while maximizing readable text width on phones |
| **Pagination** | Page-based (`?page=N`) with site-wide defaults (`25` topics/board, `20` posts/topic) plus `/posts/{id}` permalinks and SMF offset-to-page conversion | Shared `?page=N#post-Y` links resolve to the exact same page for every viewer |
| **User Profiles** | Classic rich profiles: avatar, custom title, group badges, post count, join/last-active dates, signature, `Overview`/`Posts`/`Topics` tabs, plugin tabs, and SMF-compatible custom profile fields | Matches user expectations for established bulletin-board communities from v1.0 |
| **Multi-Theme Engine** | Installed themes in `themes/<theme_id>/` with `theme.toml` manifests, parent inheritance (`extends = "default"`), arbitrary named `color_schemes`, swappable `macros/icons.html`, per-user & per-board selection, stable HTMX/`data-bw-*` hooks, disk hot-reload, and `/admin/*` default-theme isolation | Supports clean SMF-style layouts as well as radically styled retro BBS/CRT themes safely without duplicating admin templates or locking admins out |
| **RBAC Precedence** | Deny-wins across non-admin groups (matching SMF `add_deny`), `is_admin` bypass, and board-scoped moderator bundle on assigned boards (overridable by explicit group `deny`) | Gives predictable permission isolation, supports mute/restriction override groups cleanly, and aligns with SMF permission imports |
| **TOTP 2FA Policy** | Optional TOTP 2FA for all users with per-group `groups.require_2fa` enforcement, 10 single-use hashed recovery codes, and audit-logged admin emergency reset | Lets communities mandate 2FA on Admins/Moderators (or any group) while keeping member adoption optional |
| **Sessions & Login** | Server-side DB sessions (rolling `30d` Remember Me / `24h` standard, `90d` absolute cap; immediate revocation on logout/ban/password change); case-insensitive `username` OR `email` login keeping `username` (`member_name`) separate from `display_name` (`real_name`) | Supports instant session revocation, protects `smf_sha1` username-bound verification, and matches modern login expectations |
| **Language & Runtime** | **Rust** locked in (Axum + MiniJinja + `sqlx`/PostgreSQL) | Delivers ~25–50 MB RAM footprint, predictable tail latency, compile-time SQL/ownership safety, zero runtime EOL treadmill, and long-term OSS durability |
| **Topic Prefixes & Discovery** | Curated per-board Topic Prefixes (`topic_prefixes`, optional styling & `require_prefix`, board filtering) in Core v1.0 (freeform tags post-v1.0); chronological Recent Posts feed (`/recent`); per-user Ignore/Mute individual topics | Organizes boards cleanly without tag clutter, gives SMF-style recent activity firehose, and preserves SMF HideTopic/unwatched workflows |
| **Composer & Feeds** | Clipboard image paste-to-upload in composer; RSS/Atom feeds (`/feed`, `/boards/{id}/feed`, `/topics/{id}/feed`) with revocable, permission-scoped per-user private feed tokens | Speeds up image sharing without external image hosts and lets feed readers work securely even in private-forum mode |
| **Moderation & Social Scope** | Thread-level reply bans (`topic_reply_bans`, optional expiry); User Ignore collapses posts to 1-line revealable stubs, blocks PMs/notifications, and collapses attributed quotes (`data-quote-author`); classic post-count ranks/badges + Wave 3 `bw-activity` (no calendar/wall/trophies); official starter `retro-bbs` theme alongside `default` | Gives moderators surgical de-escalation without site bans, keeps ignored users unobtrusive, stays lean in Core v1.0, and dogfoods the multi-theme engine |
| **Hard Anti-Features** | Honest chronology & numbered pages only; zero telemetry/external CDNs/nag banners; lossless raw content; no mandatory third-party CAPTCHA/SSO; no dark-pattern popups or public reading walls | Protects user privacy, content fidelity, and classic bulletin-board usability permanently (see [NON_GOALS.md](../NON_GOALS.md)) |
| **External Images (`[img]`)** | Allow `https://` external images with `loading="lazy" referrerpolicy="no-referrer"`; render legacy `http://` image URLs as clickable links by default (configurable toggle) | Prevents mixed-content browser warnings and referrer leakage without forcing external image proxies in v1.0 |
| **Raw HTML & Legacy `[html]`** | Always escape raw HTML in posts, render legacy `[html]` tags as escaped literal code blocks by default, and pass every rendered post through `ammonia` | Eliminates raw-HTML XSS vectors while preserving historical `[html]` post contents legibly |
| **Attachment Storage (`BlobStore`) & CDN Offloading** | Local sharded filesystem `BlobStore` + optional `storage.static_cdn_url`, pull-zone headers, and `X-Accel-Redirect` in Wave 1; S3/R2 `BlobStore` with short-lived `presign_get` CDN redirects in Wave 3 (v1.0) | Keeps single-binary self-hosting simple, supports high-traffic CDN offloading on public boards, and preserves private-forum/restricted-board RBAC via short-lived presigned URLs |
| **Read-State Engine** | 3-tier monotonic cutoff formula (`GREATEST(users.read_cutoff_post_id, board_read_state.mark_read_cutoff_post_id, topic_read_state.last_read_post_id)`), page-accurate topic progress, and server-side future-cutoff clamping | Eliminates stale-tab Mark Read races, scales O(1) for "Mark All Read", tracks partial multi-page reading accurately, and blocks tampered future cutoffs |
| **Cloudflare / WAF & Anti-Hammering** | Explicit `network.client_ip_header` (`peer` \| `x-forwarded-for` \| `cf-connecting-ip` \| `true-client-ip`) strictly gated by `network.trusted_proxies` CIDRs, authoritative `site.public_url`, 3-layer login brute-force defense (`Per-IP`, `Per-(IP, Account)` persisted in `auth_lockouts`, `Global Distributed Spray Guard`), bounded Argon2id semaphore, and Fail2ban/CrowdSec structured logs | Prevents IP spoofing and Host-header injection behind Cloudflare/WAFs, stops credential hammering without permanent lockouts or Argon2id CPU/RAM DoS, and keeps authenticated HTML uncached at the edge |
| **Schema Independence** | PostgreSQL schema designed cleanly for Boardwright first; dialect-extensible `body_format` / `password_scheme` and source-agnostic `legacy_id_map` | Importers (SMF, phpBB, MyBB, etc.) adapt into Boardwright via `bw-import` IR rather than dictating Boardwright's data model |
| **Build Sequence** | **Core Product First (Phase 1 → Phase 4):** Standalone core forum + `boardwright dev seed` scale seeder (`v0.1` → `v0.5`) before SMF migration suite (`v0.8`) and ops polish (`v1.0`) | Keeps the design 100% Boardwright-first, delivers a clickable themeable forum sooner, and still validates scale early via synthetic seeding |
| **Future-Proof Plugin API** | `BoardwrightPlugin` supports `permissions()`, `before_post_create` / `before_user_register` guards, `bbcode_tags()`, `job_handlers()`, 11 UI slots, theme-overridable plugin templates, **Phase 4 (`v1.0`) 6-boundary WASM sandbox** (`extism` + `frontend_js` gate + `plg_kv_store`), `.bwp` FIPS 204 ML-DSA-87 post-quantum signing (CNSA 2.0 Level 5), `installed_plugins` tamper pinning, capability-diff upgrades, and a post-v1.0 signed-registry Community Center blueprint | Lets native Rust plugins and multi-language third-party `.wasm` plugins ship safely with supply-chain verification, tamper quarantine, and clean upgrades |
