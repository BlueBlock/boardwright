# Boardwright — Explicit Non-Goals

Clear boundaries keep a side-project OSS forum focused and shippable. The items below are **explicit non-goals** (either permanently, or strictly out of scope through v1.0).

---

## Permanent Non-Goals

1. **No PHP in the core:** Boardwright is pure Rust + HTML/CSS + minimal progressive-enhancement JS. It will not embed PHP or wrap legacy PHP code.
2. **No SMF file-patching mod compatibility:** Boardwright will never parse or apply SMF `Modification.xml` package patches. Extensions are built against structured Rust hooks, sandboxed drop-in WASM plugins, and outgoing signed webhooks.
3. **No SMF trademarks in branding:** Boardwright is an independent clean-room project. Names like "SMF" or "Simple Machines" are used strictly to describe data-migration compatibility.
4. **No lossy BBCode-to-Markdown conversion or silent content rewriting:** Converting years of nested, quirky BBCode into Markdown silently corrupts historical posts. Historical posts retain `body_format = 'smf_bbcode'` verbatim and render through `bw-bbcode` + `ammonia`, and new posts never suffer silent auto-rewriting or lossy WYSIWYG round-trip stripping.
5. **No Discourse-style infinite-scroll / algorithmic feeds / low-density SPA UX:** Boardwright commits to honest chronological ordering and classic bulletin-board ergonomics — numbered pagination, compact scannable rows, clear board hierarchies, and fast server-rendered pages (never algorithmic topic sorting or "top posts" hiding).
6. **No telemetry, external CDNs, or commercial nag banners:** Zero phone-home telemetry, zero external CDNs/fonts/analytics loaded by default (all core assets are self-hosted/embedded), and no "upgrade/commercial" nag banners.
7. **No mandatory third-party CAPTCHA or external OAuth/SSO lock-in:** Core authentication and registration must remain self-contained (built-in honeypot, submit timing, invite codes, and optional Q&A) without requiring external CAPTCHA or SSO providers.
8. **No dark-pattern prompts:** Never inject intrusive cookie banners, newsletter popups, or "sign up to keep reading" interstitial walls on public forums.

---

## Out of Scope Through v1.0 (Re-evaluate Post-v1.0)

1. **No SQLite backend before v1.0:** Supporting PostgreSQL + SQLite simultaneously forces dual migrations, dual locking semantics, and dual FTS implementations (`tsvector` vs `FTS5`). PostgreSQL only keeps v1.0 fast, clean, and reliable.
2. **No mandatory external search daemon before v1.0:** PostgreSQL Full-Text Search (`tsvector` + GIN) provides permission-filtered search in a single transactional query. Tantivy or Meilisearch remain optional post-v1.0 scale upgrades.
3. **No full SPA / client-side routing rewrite:** Server-rendered MiniJinja + HTMX keeps complexity low and accessibility high.
4. **No ActivityPub federation before v1.0:** Federation adds significant protocol and moderation surface area; keep v1.0 focused on self-hosted community excellence first.
