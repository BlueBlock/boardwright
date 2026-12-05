# Boardwright

**A fast, classic-density community forum written in Rust, with first-class SMF migration.**

Boardwright is a clean-room Rust reimplementation of classic bulletin-board forum software. It is built for communities that value traditional threaded structure, high information density, sub-20ms server-rendered pages, straightforward self-hosting, and a reliable migration path away from aging PHP forum stacks.

> **Status:** Specification and implementation planning complete; ready to begin Phase 1 (Core Forum). See [docs/ROADMAP.md](docs/ROADMAP.md) and [docs/specs/README.md](docs/specs/README.md).

## Why Boardwright?

- **Classic high-density UX:** Categories, sub-boards, numbered pagination, compact scannable topic lists, jump-to-first-unread, and keyboard/mobile-friendly ergonomics — without endless scroll or heavy client-side SPA overhead.
- **First-class SMF 2.0 & 2.1 migration:** Built around a dedicated audit and import pipeline (`boardwright audit smf` / `boardwright import smf`) that preserves IDs, raw BBCode history, attachments, polls, private messages, permissions, read state, and legacy URLs, plus transparent verify-and-rehash password upgrades on first login.
- **Extensible without file patching:** Compile-time Rust trait plugins for core extensions alongside signed outgoing webhooks for external integrations — no fragile core-file modification XMLs.
- **Single-binary + PostgreSQL simplicity:** Server-rendered HTML via Axum + MiniJinja (overridable themes on disk) + HTMX, backed by PostgreSQL (`sqlx` + native full-text search).

## Core Technical Stack

| Layer | Choice | Notes |
|---|---|---|
| Language & Runtime | Rust + Tokio + Axum | Static binary, low memory footprint, async I/O |
| Templates & Frontend | MiniJinja + HTMX + minimal vanilla JS | Overridable themes without recompiling; progressive enhancement |
| Database | PostgreSQL (`sqlx`) | Compile-time checked SQL; PostgreSQL-only through v1.0 |
| Search | PostgreSQL Full-Text Search (`tsvector` + GIN) | Single-query permission-filtered search with zero sync lag |
| Auth | Argon2id + transparent legacy verify/rehash + TOTP 2FA | Supports upgrading SMF bcrypt and legacy SHA-1 hashes seamlessly |
| Content Rendering | Clean-room `bw-bbcode` + `ammonia` HTML sanitizer | Preserves raw historical BBCode verbatim; supports Markdown for new posts |
| Extensions | Rust trait hooks + sandboxed WASM (`extism`) + signed webhooks | Native first-party plugins + drop-in third-party `.wasm` bundles (`v1.0`) |

## Planned Workspace Layout

```text
boardwright/
├── crates/
│   ├── bw-core/         # Domain models, RBAC permissions, read-state engine, plugin traits
│   ├── bw-bbcode/       # Clean-room SMF BBCode parser + ammonia sanitizer
│   ├── bw-db/           # PostgreSQL migrations and sqlx repositories
│   ├── bw-import/       # Canonical Import IR, ID reservation, dry-run & parity engine
│   ├── bw-import-smf/   # SMF 2.0 / 2.1 auditor and MySQL source adapter
│   ├── bw-plugins/      # First-party plugins (embeds, bookmarks, activity stats)
│   ├── bw-web/          # Axum HTTP server, MiniJinja themes, HTMX handlers, legacy redirects
│   └── bw-cli/          # Unified binary: serve, audit smf, import smf, setup
├── themes/default/      # Overridable MiniJinja templates + Light/Dark CSS variables
└── docs/                # Project brief, architecture, migration design, roadmap, non-goals
```

## Roadmap Summary

Boardwright is built **Core Product First** across four independently shippable phases:

1. **Phase 1 — v0.1 Standalone Core Forum:** Live HTML/CSS theme prototypes (`default` + `retro-bbs`), PostgreSQL schema + `boardwright dev seed` scale seeder, multi-theme SSR browsing, `/recent`, FTS search, auth/2FA/private-forum/anti-hammering, dual-format composer (`markdown` + `smf_bbcode` + clipboard paste), and cutoff-safe unread tracking.
2. **Phase 2 — v0.5 Daily-Driver Beta:** Threaded PMs, polls, rich profiles, user ignore, curated topic prefixes, RSS/Atom + private feed tokens, full moderation suite (including thread-level reply bans), essential admin UI + `/admin/themes`, `bw-embeds`, and `bw-bookmarks`.
3. **Phase 3 — v0.8 Migration Suite (`bw-import` + `bw-import-smf`):** Read-only `boardwright audit smf` pre-flight CLI, lossless SMF 2.0/2.1 → PostgreSQL import (`--dry-run` + Parity Verifier), legacy URL redirects, and `--delta` cutover sync.
4. **Phase 4 — v1.0 Production Ready:** Background `jobs` + SMTP mail/digests, `bw-activity` plugin, drop-in sandboxed WASM third-party plugins (`extism` + `plg_kv_store`), signed webhooks, S3/R2 presigned CDN offloading, `boardwright setup`, Docker/Cloudflare/nginx ops, and security/load audit.
5. **Post-v1.0:** `bw-reactions` plugin, SSE/WebSocket live updates, ActivityPub federation, and additional importers (`phpBB`, `MyBB`).

## Documentation

- [AGENTS.md](AGENTS.md) — Contributor and AI-agent ground rules, privacy boundary, and clean-room policy
- [docs/specs/README.md](docs/specs/README.md) — Complete 8-part technical & product specifications plus execution plan
- [docs/PROJECT_BRIEF.md](docs/PROJECT_BRIEF.md) — Vision, market positioning, feature scope, and success criteria
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — Stack tradeoffs, workspace crates, PostgreSQL v1 schema, and plugin architecture
- [docs/SMF_MIGRATION_DESIGN.md](docs/SMF_MIGRATION_DESIGN.md) — Canonical Import IR, SMF 2.0/2.1 differences, 73-table classification, and parity checks
- [docs/ROADMAP.md](docs/ROADMAP.md) — Realistic LOE estimates, Wave 0 CLI spec, and milestone gates
- [docs/NON_GOALS.md](docs/NON_GOALS.md) — Explicit scope boundaries and architectural exclusions

## License & Disclaimer

Boardwright is dual-licensed under **MIT OR Apache-2.0**.

**Clean-Room & Trademark Notice:** Boardwright is an independent, clean-room implementation. It is not affiliated with, endorsed by, or derived from Simple Machines or Simple Machines Forum (SMF). References to "SMF" describe data-migration interoperability only.
