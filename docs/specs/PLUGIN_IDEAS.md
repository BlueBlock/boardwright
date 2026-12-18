# Boardwright — Optional Plugin Ecosystem Backlog

> **Status:** Active (`PLG-001`–`PLG-006` Implemented on `feat/plugin-ecosystem-v1`; `PLG-007`–`PLG-008` Deferred)  
> **Scope:** Community-vertical, bridge, and optional extension ideas that belong cleanly **outside** Boardwright core—either as **drop-in sandboxed `.bwp` WASM plugins** (published to a signed plugin registry) or **opt-in first-party Rust plugins** (`crates/bw-plugins/`), enabled/disabled non-destructively via `/admin/plugins` and `/admin/features`.  
> **Guiding Rule:** Keep Boardwright core fast, lean, and broadly useful for every forum. Specialized verticals (classifieds, downloads directories, photo albums, external platform bridges, gamification, chat) live here as optional plugins so owners install only what their community needs—and dogfood Boardwright's plugin SDK (`docs/PLUGIN_SDK.md`, `boardwright plugin init/pack/test`).

---

## Plugin Packaging Tiers

| Tier | When to Use | Examples |
|---|---|---|
| **Drop-in `.bwp` WASM Plugin (`extism`)** | Self-contained UI slots, moderation hooks, webhooks/HTTP bridges, `plg_kv_store` persistence, zero custom SQL schema needed | Sponsor/Banner slots, Bluesky/ATProto cross-poster, simple RSS bridge, custom badges |
| **Opt-in First-Party Rust Plugin (`crates/bw-plugins/`)** | Needs rich PostgreSQL tables (`plg_<id>_*`), FTS/RBAC joins, BlobStore uploads, or heavy background jobs | Classifieds/Marketplace boards, Downloads/Resource directory, Site-wide Media Gallery & Albums |

---

## Implemented Opt-In First-Party Plugins (`default_enabled = false`)

All six primary optional plugins are strictly **disabled by default**, **non-destructive when toggled off**, RBAC-safe, Private-Forum-Mode safe, zero-CDN, surfaced in both `/admin/plugins` and `/admin/features`, and styled with `default` + `retro-bbs` theme parity.

### `PLG-001` — RSS/Atom-to-Board Feed Importer Plugin *(Implemented)*
- **Plugin ID:** `rss_importer` (`crates/bw-plugins/src/rss_importer.rs`, `plg_rss_feeds`, `plg_rss_items`) · **Priority:** `P3`
- **Origin:** Moved from `IDEA-024`
- **Summary:** Periodically polls admin-configured SSRF-pinned RSS 2.0 / Atom 1.0 feeds on the `rss_importer_poll` `scheduled_tasks` schedule (plus Admin "Poll Now" under `/admin/plugins/rss-importer`), deduplicating atomically by item GUID/URL hash and sanitizing content via `ammonia` to publish clean discussion topics in a designated board.

### `PLG-002` — Bluesky / ATProto Outbound Cross-Poster Plugin *(Implemented)*
- **Plugin ID:** `bluesky_crosspost` (`crates/bw-plugins/src/bluesky.rs`, `plg_bluesky_config`, `plg_bluesky_deliveries`) · **Priority:** `P3`
- **Origin:** Moved from `IDEA-024`
- **Summary:** Opt-in outbound syndication of newly published public board topics (title + excerpt + canonical link with exact UTF-8 byte-offset link facets) to an admin-configured Bluesky/ATProto PDS via `SecretKeyring`-encrypted app passwords (`/admin/plugins/bluesky`), strictly blocked on private/restricted boards and in Private Forum Mode (at both enqueue and worker delivery time).

### `PLG-003` — Classifieds / Marketplace Board Mode Plugin *(Implemented)*
- **Plugin ID:** `classifieds` (`crates/bw-plugins/src/classifieds.rs`, `plg_classifieds_boards`, `plg_classifieds_listings`) · **Priority:** `P2`
- **Summary:** Designate specific boards (`/admin/plugins/classifieds`) as structured Classifieds boards with typed listing fields (**Price**, **Currency**, **Location**, **Condition**, **Status:** `For Sale` / `Want to Buy` / `Pending` / `Sold` / `Expired`), filterable board-list pills, `/plugins/classifieds` RBAC-filtered directory, `classifieds_expiry_sweep` scheduled 48-hour expiry reminders & auto-expiry, and clean `Sold` strikethrough + optional auto-lock—zero payment processor lock-in.

### `PLG-004` — Downloads & Resource Directory Plugin *(Implemented)*
- **Plugin ID:** `downloads` (`crates/bw-plugins/src/downloads.rs`, `plg_downloads_*`) · **Priority:** `P3`
- **Summary:** Structured file/resource catalog (`/plugins/downloads`, `/admin/plugins/downloads`) with board-RBAC-anchored categories, version history, Markdown/ammonia changelogs, EXIF-stripped screenshots, SHA-256 digests, download counters, RBAC-scoped `BlobStore` / S3 downloads (`Content-Disposition: attachment` + `nosniff`), and an automatically linked forum discussion topic per resource.

### `PLG-005` — Site-Wide Photo/Media Gallery & Member Albums Plugin *(Implemented)*
- **Plugin ID:** `gallery` (`crates/bw-plugins/src/gallery.rs`, `plg_gallery_*`) · **Priority:** `P3`
- **Summary:** Browsable site-wide media gallery (`/plugins/gallery`, `/admin/plugins/gallery`) aggregating RBAC-filtered thread photo attachments alongside member albums (`public` / `members` / `private` visibility) with zero-CDN `<dialog>` lightbox browsing, optional captions & tags, strict raster magic-byte validation, and mandatory automatic lossless **EXIF/GPS metadata stripping** on upload (never exposing user GPS coordinates).

### `PLG-006` — Privacy-First Self-Hosted Sponsor & Banner Slots Plugin *(Implemented)*
- **Plugin ID:** `sponsors` (`crates/bw-plugins/src/sponsors.rs`, `plg_sponsors_banners`) · **Priority:** `P3`
- **Summary:** Admin-configured self-hosted sponsor banners (`/admin/plugins/sponsors`) placed in `header`, `footer`, and `between_posts` UI slots with per-group exemptions (e.g., hide banners for Supporters or Staff), EXIF-stripped local image uploads, and optional aggregate local-only click/impression counters—strictly zero third-party ad-network scripts, zero cross-site tracking, and zero AdBlock-nag walls (`NON_GOALS.md` #6 & #8).

---

## Lower-Priority Community Plugin Candidates (Deferred)

- **`PLG-007` — Gamified Trophies, Milestones & Awards** *(Deferred — see `DEF-002` in `V1_5_BETA_POLISH.md`)*: Optional milestone/anniversary badge plugin for communities that want gamification without adding clutter to core.
- **`PLG-008` — Optional Real-Time Shoutbox / Chatroom** *(Deferred — see `DEF-003` in `V1_5_BETA_POLISH.md`)*: Optional live sidebar/page chatroom plugin backed by SSE for communities that explicitly want ephemeral chat alongside archival threads.
