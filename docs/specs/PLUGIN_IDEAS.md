# Boardwright — Optional Plugin Ecosystem Backlog

> **Status:** Active (Ideas / Under Review)  
> **Scope:** Community-vertical, bridge, and optional extension ideas that belong cleanly **outside** Boardwright core—either as **drop-in sandboxed `.bwp` WASM plugins** (published to a signed plugin registry) or **opt-in first-party Rust plugins** (`crates/bw-plugins/`), enabled/disabled non-destructively via `/admin/plugins` and `/admin/features`.  
> **Guiding Rule:** Keep Boardwright core fast, lean, and broadly useful for every forum. Specialized verticals (classifieds, downloads directories, photo albums, external platform bridges, gamification, chat) live here as optional plugins so owners install only what their community needs—and dogfood Boardwright's plugin SDK (`docs/PLUGIN_SDK.md`, `boardwright plugin init/pack/test`).

---

## Plugin Packaging Tiers

| Tier | When to Use | Examples |
|---|---|---|
| **Drop-in `.bwp` WASM Plugin (`extism`)** | Self-contained UI slots, moderation hooks, webhooks/HTTP bridges, `plg_kv_store` persistence, zero custom SQL schema needed | Sponsor/Banner slots, Bluesky/ATProto cross-poster, simple RSS bridge, custom badges |
| **Opt-in First-Party Rust Plugin (`crates/bw-plugins/`)** | Needs rich PostgreSQL tables (`plg_<id>_*`), FTS/RBAC joins, BlobStore uploads, or heavy background jobs | Classifieds/Marketplace boards, Downloads/Resource directory, Site-wide Media Gallery & Albums |

---

## Ideas / Under Review

### `PLG-001` — RSS/Atom-to-Board Feed Importer Plugin
- **Type:** Plugin (`WASM` or `First-Party Rust`) · **Priority:** `P3`
- **Origin:** Moved from `IDEA-024`
- **Summary:** Periodically polls admin-configured SSRF-checked RSS/Atom feeds on a background job schedule, deduplicating by item GUID/URL to publish clean discussion topics in a designated board (ideal for project release notes, blogs, or following external sites in a classic chronological forum UI).

### `PLG-002` — Bluesky / ATProto Outbound Cross-Poster Plugin
- **Type:** Plugin (`.bwp` WASM / Webhook) · **Priority:** `P3`
- **Origin:** Moved from `IDEA-024`
- **Summary:** Opt-in outbound syndication of new public board topics (title + excerpt + canonical link) to an admin-configured Bluesky/ATProto account via app password/token, strictly disabled for private/restricted boards and Private Forum Mode.

### `PLG-003` — Classifieds / Marketplace Board Mode Plugin
- **Type:** Plugin (`First-Party Rust` — `plg_classifieds_*`) · **Priority:** `P2`
- **Summary:** Designate specific boards as structured Classifieds boards with optional typed listing fields (**Price**, **Currency**, **Location**, **Condition**, **Status:** `For Sale` / `Want to Buy` / `Pending` / `Sold` / `Expired`), filterable board-list pills, optional auto-expiry reminders, and clean `Sold` strikethrough/lock transitions—zero payment processor lock-in.

### `PLG-004` — Downloads & Resource Directory Plugin
- **Type:** Plugin (`First-Party Rust` — `plg_downloads_*`) · **Priority:** `P3`
- **Summary:** Structured file/resource catalog with categories, version history, changelog notes, screenshots, download counters, RBAC-scoped `BlobStore` / S3 downloads, and an automatically linked forum discussion topic per resource (ideal for DIY plans, modding, firmware, and software communities).

### `PLG-005` — Site-Wide Photo/Media Gallery & Member Albums Plugin
- **Type:** Plugin (`First-Party Rust` — `plg_gallery_*`) · **Priority:** `P3`
- **Summary:** Browsable site-wide media gallery (aggregating RBAC-filtered thread attachments plus optional member-organized albums) with lightbox browsing, optional captions/tags, and strict adherence to Boardwright's automatic **EXIF/GPS metadata stripping** on upload (never auto-exposing user GPS locations).

### `PLG-006` — Privacy-First Self-Hosted Sponsor & Banner Slots Plugin
- **Type:** Plugin (`.bwp` WASM) · **Priority:** `P3`
- **Summary:** Simple admin-configured sponsor banners placed in Boardwright's UI slots (header, footer, between posts) with per-group exemptions (e.g., hide banners for Supporters or Staff) and optional local-only click/impression counters—strictly zero third-party ad-network scripts, zero cross-site tracking, and zero AdBlock-nag walls (`NON_GOALS.md` #6 & #8).

---

## Lower-Priority Community Plugin Candidates (Previously Deferred from Core)

- **`PLG-007` — Gamified Trophies, Milestones & Awards** *(see `DEF-002` in `V1_5_BETA_POLISH.md`)*: Optional milestone/anniversary badge plugin for communities that want gamification without adding clutter to core.
- **`PLG-008` — Optional Real-Time Shoutbox / Chatroom** *(see `DEF-003` in `V1_5_BETA_POLISH.md`)*: Optional live sidebar/page chatroom plugin backed by SSE for communities that explicitly want ephemeral chat alongside archival threads.
