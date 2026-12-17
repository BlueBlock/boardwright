# Boardwright

**A fast, classic-density, post-quantum-hardened community forum written in Rust — with clean-room migration adapters for SMF, phpBB, MyBB, Discourse, and XenForo.**

Boardwright is a clean-room Rust forum engineered for communities that value honest chronological threads, high information density, sub-20ms server-rendered pages, zero SPA bloat, straightforward single-binary + PostgreSQL self-hosting, and effortless long-term durability.

> **Status:** **v1.5 Complete** — All 12 workspace crates compile cleanly with `unsafe_code = "forbid"`, zero Clippy warnings, and end-to-end PostgreSQL integration test coverage. See [docs/ROADMAP.md](docs/ROADMAP.md).

---

## Highlights

- **Classic High-Density Chronological UX:** Categories, sub-boards, numbered pagination, compact scannable rows, 3-tier monotonic cutoff-safe unread tracking (zero stale-tab "Mark All Read" races), jump-to-first-unread, curated prefixes, and optional topic tags (`GET /tags/{slug}`).
- **Beyond Classic Ergonomics (`v1.1`):**
  - **Threadmarks, Reader Mode (`?reader=1`), Thread Media Gallery (`?gallery=1`), OP-Only Filter, & In-Thread Search.**
  - **Highlight-to-Quote, Cross-Page Multi-Quote, Cross-Device Auto-Saved Drafts, & Clipboard Image Paste with Automatic Lossless EXIF/GPS Stripping.**
  - **Wiki-Grade RBAC-Filtered Internal Backlinks ("Mentioned In...") & Per-Board Q&A Accepted Solutions.**
  - **Optional Non-Intrusive SSE Live Updates (`GET /events/stream`), `Ctrl+K` / `/` Command Palette + `j`/`k` Navigation, `@mention` Autocomplete, & First-Party `bw-reactions` + `.zip` Smiley Pack Manager.**
  - **Static HTML "Time Capsule" Export (`boardwright archive export`) & Self-Serve GDPR "Download My Data" ZIP Export.**
- **Crypto-Agile & Post-Quantum Hardened Security:**
  - **Pure-Rust WebAuthn Passkeys** (ES256 / ES384 / RS256, zero OpenSSL) + TOTP 2FA (with per-group `require_2fa` and replay guard) + Argon2id + transparent legacy `$2y$`/SMF SHA-1 verify-and-rehash.
  - **`v2:` Dual-AEAD Cascade** (`XChaCha20-Poly1305` wrapping `AES-256-GCM` with `HKDF-SHA512` subkeys) + `SecretKeyring` online zero-downtime key rotation (`boardwright maintain rotate-secrets`).
  - **Dual-Family Post-Quantum Plugin Signing:** FIPS 204 **ML-DSA-87** (lattice) + FIPS 205 **SLH-DSA-SHAKE-256f** (hash-based) `.bwp` bundle & static Community Center registry verification.
  - **Dual-Hash Signed Webhooks** (`X-Boardwright-Signature-256` + `X-Boardwright-Signature-512`), `PrivateForumGuard`, 3-layer anti-login-hammering, New-Member Probation, Private Staff Notes, and Per-Topic Slow Mode / Scheduled Auto-Lock.
- **Power-User Search + Optional External Scale Backend (`v1.4`):**
  - Structured operators (`author:`, `board:`, `tag:`, `is:solved`, `has:attachment`, `in:title`, `after:`, `before:`), Saved Searches, RBAC-filtered PostgreSQL FTS by default, plus opt-in `Meilisearch` backend with transparent PG fallback and `boardwright maintain reindex-search`.
- **Opt-In ActivityPub Federation Bridge (`v1.2`–`v1.3`):**
  - WebFinger, NodeInfo 2.1, per-board `Group` actors (P-256 + ML-DSA-87 `assertionMethod`), signed inbox (`Follow`/`Undo` + opt-in moderated `Create(Note)` remote replies), and defederation domain blocklists (`suspend`/`silence` with subdomain matching) — **off by default and strictly hard-blocked in Private Forum Mode or restricted boards**.
- **Clean-Room 5-Platform Migration Suite:**
  - `boardwright audit|import smf` (SMF 2.0 & 2.1, lossless BBCode, `--dry-run`, `--delta`, legacy URL redirects, parity verifier)
  - `boardwright audit|import phpbb` (phpBB 3.x s9e XML & UID BBCode normalizer, `$2y$`/`$argon2id$`)
  - `boardwright audit|import mybb` (MyBB 1.8 MyCode normalizer)
  - `boardwright audit|import discourse` (Discourse PostgreSQL, native Markdown preserved)
  - `boardwright audit|import xenforo` (XenForo 2.x, `$2y$` bcrypt extraction & `[QUOTE]`/`[USER]` normalization)

---

## Workspace Layout (12 Crates)

```text
boardwright/
├── crates/
│   ├── bw-core/             # Domain models, RBAC, read-state, crypto-agility, search parser, WebAuthn, EXIF strip
│   ├── bw-bbcode/           # Clean-room BBCode & Markdown renderer + ammonia HTML sanitizer
│   ├── bw-db/               # PostgreSQL migrations (0001–0009) & sqlx repositories
│   ├── bw-plugins/          # First-party plugins (embeds, bookmarks, activity, reactions), Extism WASM sandbox & PQ registry
│   ├── bw-web/              # Axum HTTP server, MiniJinja multi-theme engine, SSE, ActivityPub, search backend & worker
│   ├── bw-import/           # Source-agnostic Import IR, collision resolver, bulk loader & parity verifier
│   ├── bw-import-smf/       # SMF 2.0 / 2.1 auditor & MySQL importer
│   ├── bw-import-phpbb/     # phpBB 3.x auditor & MySQL importer
│   ├── bw-import-mybb/      # MyBB 1.8 auditor & MySQL importer
│   ├── bw-import-discourse/ # Discourse PostgreSQL auditor & importer
│   ├── bw-import-xenforo/   # XenForo 2.x auditor & MySQL importer
│   └── bw-cli/              # Unified `boardwright` binary
├── themes/
│   ├── default/             # Light / Dark responsive classic bulletin-board theme
│   └── retro-bbs/           # Amber / Green / Classic-Paper CRT BBS starter theme
└── docs/                    # Architecture, specs (v1.0–v1.4), roadmap, and non-goals
```

---

## Quick Start

### Docker Compose (Production)
```bash
# Generate keys and start PostgreSQL 17 + Boardwright:
docker compose up -d

# Optional: include Meilisearch scale search engine:
docker compose --profile meilisearch up -d
```

### Local Development (Windows PowerShell)
```powershell
powershell -ExecutionPolicy Bypass -File ".\scripts\dev.ps1"
```

### CLI Setup & Seed
```bash
cargo run -p bw-cli -- setup --database-url postgres://... --admin-user admin
cargo run -p bw-cli -- dev seed --database-url postgres://... --users 50 --topics 200 --posts 2000
cargo run -p bw-cli -- serve --config ./boardwright.toml
```

---

## Documentation

- [AGENTS.md](AGENTS.md) — Contributor & AI-agent rules, privacy boundary, and clean-room policy
- [docs/ROADMAP.md](docs/ROADMAP.md) — Complete milestone history (Phases 1–9)
- [CHANGELOG.md](CHANGELOG.md) — Release history and highlights
- [boardwright.toml.example](boardwright.toml.example) — Annotated configuration template
- [docs/specs/README.md](docs/specs/README.md) — Core v1.0 specifications
- [docs/specs/V1_1_BEYOND_CLASSIC.md](docs/specs/V1_1_BEYOND_CLASSIC.md) — v1.1 Wave 1 & 2 specification
- [docs/specs/V1_2_ECOSYSTEM.md](docs/specs/V1_2_ECOSYSTEM.md) — v1.2 PQ Registry, ActivityPub & phpBB specification
- [docs/NON_GOALS.md](docs/NON_GOALS.md) — Explicit architectural boundaries

## License & Disclaimer

Dual-licensed under **MIT OR Apache-2.0**.

**Clean-Room & Trademark Notice:** Boardwright is an independent, clean-room implementation. References to SMF, phpBB, MyBB, Discourse, and XenForo describe data-migration interoperability with documented public database schemas only.
