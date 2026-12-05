# Boardwright — Project Brief

**A modern, high-performance classic bulletin-board forum written in Rust, with first-class SMF migration support.**

---

## 1. Intent & Goals

Boardwright is a clean-room reimplementation of classic bulletin-board forum software in Rust. Its primary early wedge is making it safe, predictable, and straightforward for existing **SMF (Simple Machines Forum)** communities — on both SMF 2.0 and SMF 2.1 — to audit and migrate their data with minimal disruption.

Once a solid importer and classic core exist, Boardwright deliberately diverges from SMF in architecture, UX polish, security defaults, and extensibility.

This is **not** a PHP fork, a drop-in binary replacement, or a mod-XML emulator. It is a new Rust codebase that understands SMF data schemas, BBCode, attachment layouts, and historical URLs so communities can leave legacy PHP stacks behind without losing years of history.

---

## 2. Market Context & Positioning

There is genuine, underserved demand among technical, hobby, and niche communities that want searchable, asynchronous, self-hosted threaded discussion without:
- **Aging PHP forum software** (slow release cycles, file-patching mod ecosystems, PHP runtime maintenance burden, SMF 2.0 reaching end-of-life in late 2026).
- **Discourse-style UX** (heavy container footprint, endless scroll, low information density, client-heavy SPA feel).
- **Chat silos** (Discord's ephemerality and poor long-term searchability) or pure link-aggregators (Lemmy).

### Target Audience

| Audience | Fit | Why Boardwright Appeals |
|---|---|---|
| Existing SMF 2.0 / 2.1 admins (and later phpBB / MyBB) | **Strongest** | Direct 2.0 & 2.1 migration without painful multi-hop PHP upgrades, lossless history, single-binary ops |
| Rust developers & self-hosters | **High** | Clean idiomatic workspace, low memory footprint (~30–80 MB), Postgres-backed, MIT/Apache-2.0 |
| New classic-style communities | **Moderate** | Fast SSR, crisp mobile-friendly Light/Dark theme, traditional numbered pagination |
| Mass-market enterprise / huge SaaS | **Out of scope** | Intentionally focused on self-hosted classic forums |

### Avoiding the "Empty Forum Rewrite" Trap

Most experimental Rust forum projects stall because they build CRUD forms in a vacuum with no real migration dataset. Boardwright avoids that by shipping **migration audit tooling and a read-only archive viewer first** (Waves 0–1), validating real-world corpus edge cases, import speed, and FTS latency before locking in the full interactive feature set.

---

## 3. Naming & Brand Identity

**Name:** **Boardwright**  
*(A "wright" who builds durable bulletin boards.)*

- Unmistakably signals classic bulletin-board software without tying the brand to a programming language (`RustBB`) or colliding with existing forum/tooling projects (`ForumForge`, `Fora`, `Rostra`, `IronBB`).
- Neutral, clean OSS identity (`Powered by Boardwright`, `boardwright` CLI, `bw-*` workspace crates).
- Independent clean-room project: no Simple Machines trademarks in branding; "SMF-compatible" / "imports from SMF" is used strictly as a factual description of migration tooling.

---

## 4. Essential Feature Scope (MVP → v1.0)

### Migration & Compatibility
- **SMF 2.0 & 2.1 pre-flight auditor (`boardwright audit smf`):** Inspects source database/dump, checks password hash formats, attachment disk health, mod/table inventory, and BBCode tag coverage before migrating.
- **Lossless importer (`boardwright import smf`):** Migrates users, membergroups, categories/boards, topics, posts, attachments (plus thumbnails), polls, private messages, bans, permissions, and read state with dry-run mode, ID preservation, and parity verification.
- **Zero-friction password upgrade:** Transparently verifies existing SMF bcrypt (`$2y$`) and legacy SMF 2.0 salted SHA-1 hashes on first login and upgrades them to Argon2id.
- **Legacy URL compatibility:** Built-in redirect middleware for historical `?topic=X.msgY`, `?board=X.0`, `?action=dlattach`, and profile URLs so internal post links and bookmarks never break.

### Core Forum
- **Classic hierarchy & high density:** Categories, nested boards, topics, posts, true numbered pagination, jump-to-first-unread.
- **Access & security:** Public or **private-forum (`allow_guest_access = false`)** mode, flexible membergroups & per-board permissions, TOTP 2FA, CSRF protection, rate limiting.
- **Cutoff-safe unread engine:** Accurate per-board and per-topic unread tracking with explicit message-ID cutoff semantics on "Mark as Read" so stale browser tabs never mark unseen newer posts as read.
- **Rich posting & media:** Dual `smf_bbcode` and `markdown` post formats, tolerant clean-room BBCode renderer + `ammonia` HTML sanitizer, drafts, live preview, multi-quote, attachment uploads with lightbox.
- **Communication & engagement:** Private messages (conversations/labels), polls, notifications/mentions, PostgreSQL Full-Text Search (permission-filtered).
- **Moderation suite:** Lock, sticky, move, split, merge, soft-delete, approval queue, user reports, warnings, bans, and immutable moderation audit log.
- **Responsive Light + Dark default theme:** Mobile-friendly, overridable via MiniJinja templates and CSS custom properties.

### Admin & Operations
- Clean admin panel: site settings, board/category editor, group/permission matrix, user management, import status & diagnostics.
- Background job runner: SMTP mail queue, digest emails, scheduled cleanup, async attachment thumbnailing.
- Single static binary + official `docker-compose.yml` + structured logging/health endpoints.

### First-Party Built-In Plugins (Dogfooding the Plugin API)
- **`bw-embeds`:** Safe rich embeds (YouTube, social/X links with fallback card cache, configurable allowlist).
- **`bw-bookmarks`:** Personal message and topic bookmarks.
- **`bw-activity`:** Board-index activity panel and historical per-board posting/activity analytics.

---

## 5. Post-v1.0 Divergence Roadmap

- **`bw-reactions`:** Configurable post reactions / topic ratings plugin.
- **Live updates:** Optional SSE / WebSocket topic and alert notifications.
- **Federation:** Optional ActivityPub bridge.
- **Additional importers:** `bw-import-phpbb` and `bw-import-mybb` built on the shared `bw-import` intermediate representation.

---

## 6. Success Criteria & Licensing

- An existing SMF 2.0 or 2.1 community can audit, dry-run, and migrate its data into Boardwright and operate smoothly with preserved history and URLs.
- Common forum views render server-side in tens of milliseconds with a fraction of the RAM/CPU footprint of legacy PHP stacks.
- New self-hosted communities can deploy cleanly via a single binary or Docker Compose and customize themes without recompiling Rust.
- **License:** Dual-licensed under **MIT OR Apache-2.0**.
