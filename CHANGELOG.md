# Changelog

All notable changes to Boardwright are documented in this file.

## [1.5.5] - 2026-12-18

### Added / Improved
- **High-Contrast Board/Topic Status Icons & Multi-Column Sub-Board Grid (`BP-013`):** Replaced plain `currentColor` circles on the board index with 3-state double speech-bubble SVG icons (`board_unread`, `board_sub_unread`, and muted low-opacity `board_read` + matching `retro-bbs` ASCII glyphs), wired the 3px left unread row accent bar across board and topic lists, and replaced inline sub-board pills with a labeled responsive multi-column **Sub-boards** grid featuring per-sub-board status icons and rolled-up `(topics/posts)` counts.
- **Last Poster Attribution & Compact Mini Avatars (`BP-014`):** Added last-poster display name attribution (`by <author>` linked to profile) on topic list rows (`board_view.html`) and compact 30px circular mini avatars (with deterministic color-coded initials fallback) in **Last Post** columns on both the board index and topic lists, respecting each viewer's `hide_avatars` preference.
- **Composer Formatting Toolbar, Live Server Preview, File Picker & Edit-Post Uploads (`BP-015`):** Added a Markdown/BBCode-aware formatting toolbar (**Bold**, **Italic**, **Strike**, **Link**, **Img**, **Quote**, **Code**, **List**, **Spoiler** + `Ctrl+B`/`Ctrl+I`), live server-rendered **Write | Preview** tabs (`POST /composer/preview` now populated with site smileys, `base_path`, and draft/post attachments so BBCode `[attach=ID]` and smileys preview accurately), a clickable **Attach File** picker, format-aware drag-and-drop (with file-only dropzone overlay) & clipboard paste, visual **Uploaded Attachments** thumbnail chips with `Insert` / `Remove` (`DELETE /composer/attachments/{id}`), and a **Smiley Picker** popover across New Topic, Reply, Quick Reply, and **Edit Post**. Also raised Axum's `DefaultBodyLimit` to match `server.max_request_body_bytes` and enforced per-board `attachment.upload` permission on bind.
- **Board Index Collapsible Categories, RSS Links & Sub-Board Activity Rollup (`BP-016`):** Wired persisted `[data-bw-collapse-toggle]` category collapse buttons (`localStorage`), surfaced subtle per-board RSS feed links (`/boards/{id}/feed`), and rolled up accessible descendant sub-board topic/post counts and newest `Last Post` bottom-up onto parent boards (strictly RBAC-filtered, excluding redirect boards).
- **Topic List Ergonomics (`BP-017`):** Added compact inline multi-page jump links (`[1] [2] … [N]`) on multi-page topics, a topic **Sort** selector (`Last Post`, `Newest`, `Most Replies`, `Most Views`, `Highest Rated`, `Title`) preserving active filters/prefixes and sticky order, and batched **Participated**, **Poll**, and **Attachment** indicators.
- **Thread Reading Polish (`BP-018`):** Added a 1-click **Quote** button (`GET /posts/{id}/quote`, stripping nested quotes and matching the replier's format), an **`OP`** badge on topic-starter posts, one-click **Copy Link** feedback on post permalinks, **Jump to Bottom / Back to Top** links, clean `<details>` popovers replacing always-open inline Report and Threadmark textboxes, and RBAC-aware **"Viewing this board / topic"** presence strips.

### Fixed
- **Edit Post Attachment Binding & Removal (`BP-015`):** `POST /posts/{id}/edit` now binds newly dragged/pasted/picked `attachment_ids` to the edited post, supports detaching/removing existing attachments (`remove_attachment_ids`) with `storage_key` ref-counting before blob deletion, and refreshes `body_html_cache` with the post's final attachment set and custom smileys.
- **Mobile Board Index Card Alignment:** Fixed mobile (`<= 720px`) CSS specificity on `.bw-table td.bw-col-icon` so board titles and descriptions stay crisply aligned beside the status icon with zero clipping or horizontal overflow.

## [1.5.4] - 2026-12-18

### Added / Improved
- **Optional Third-Party SMF Mod Table Importers (`BP-012`):** Extended `bw-import` and `bw-import-smf` to automatically detect and idempotently (`ON CONFLICT DO NOTHING`) import popular optional SMF mod tables when present: post reactions (`{prefix}rates_types` + `{prefix}rates` → `plg_reactions_*`), message bookmarks (`{prefix}message_bookmarks` → `plg_bookmarks_items`), and topic ratings (`{prefix}topic_ratings` → `topic_ratings` + recalculated `topics.rating_avg` / `rating_count`, supporting both per-user and aggregate schemas and automatically enabling ratings on boards with imported ratings). Also added the optional generic `--import-activity-peaks-table <TABLE>` CLI flag on `boardwright import smf` for importing historical monthly online peaks into `plg_activity_monthly`, and updated `boardwright audit smf` to classify these tables under `optional_plugin`.
- **Attachment Import Resilience (`BP-012`):** Hardened `bw-import` and `bw-import-smf` attachment ingestion so disk files whose size differs from source metadata are still ingested cleanly using actual disk bytes and SHA-256 (`attachments_size_mismatch` count + summary warning), and missing/unreadable disk files are counted and logged in `summary.warnings` without aborting the import.

### Fixed
- **Full-Composer Attachment Binding:** `themes/default/pages/composer.html` now unconditionally wires `data-bw-composer-form`, `data-draft-url`, `data-upload-url`, and `<input type="hidden" name="attachment_ids" data-bw-attachment-ids>` so clipboard-pasted or uploaded draft attachments on the full New Topic and Reply pages always bind to the published post (preventing orphaned draft attachments).

## [1.5.3] - 2026-12-18

### Added / Improved
- **Per-Board 1–5 Star Topic Rating Bar & Search Filter (`BP-009`):** Added migration `0013_topic_ratings_ip_allowlist_and_gifs.sql` (`boards.enable_topic_ratings`, `topic_ratings`, `topics.rating_avg` / `rating_count`), per-board admin enable toggle in `/admin/boards`, interactive CSRF-protected 1–5 star topic rating bar (`POST /topics/{id}/rate` with progressive AJAX + plain HTTP fallback and clear button), compact star badges on board topic rows, and structured Search filtering via `rating:>=N` / `min-rating:N` and the `/search` minimum-rating selector.
- **Per-User Login IP Allowlist (`BP-010`):** Added optional per-user allowed login IPv4/IPv6 CIDR restrictions (`users.allowed_login_cidrs`) in `/settings/account` with current detected IP display and self-lockout protection, enforced on both password and WebAuthn passkey logins against trusted client IP (`audit_log` recorded on denial), with an admin emergency **Clear IP Lock** control in `/admin/users`.
- **Privacy-First Opt-In Composer GIF & Sticker Picker (`BP-011`):** Added self-hosted GIF/WebP/PNG sticker & `.zip` pack uploads under `/admin/fields` served locally via `/assets/gifs/{filename}` (`X-Content-Type-Options: nosniff`, EXIF/metadata stripped, zero third-party requests), plus a strictly opt-in server-proxied external provider option (`composer.gif_provider = none|giphy|tenor`, disabled by default) under `/admin/settings` and authenticated `GET /api/gifs/search`. The composer `GIF / Sticker` button stays hidden unless at least one local sticker or external provider is configured.
- **Secondary Thread Toolbar Decluttering (`BP-006b`):** Grouped secondary thread utilities (`Reader Mode`, `Thread Gallery`, in-thread search) into a compact **Thread Tools** disclosure menu on `topic_view.html` (auto-expanded when any secondary mode is active) while keeping primary reading and reply controls clean and uncluttered.

## [1.5.2] - 2026-12-17

### Added / Improved
- **Flagship Colorful Dark Mode (`midnight`) & `graphite` Color Schemes (`BP-006`):** Added a layered deep-navy, royal-indigo, ocean-teal, and warm-amber **Midnight Cobalt** (`midnight`) dark color scheme as the default for `themes/default/` (with migration `0012_default_midnight_theme.sql` upgrading untouched stock `auto` defaults), plus a neutral charcoal **Graphite** (`graphite`) scheme and Preferences datalist picker.
- **Zero-Noise Navigation Badges (`BP-006`):** Top-bar `PMs`, `Alerts`, and `Unread` badge pills now stay hidden when the count is `0` (`data-count="0"`) and pop in automatically as a high-contrast warm amber pill when count `> 0` (including live SSE increments).
- **Member Profile → Posts Full Bodies (`BP-005`):** `/users/{id}-{slug}?tab=posts` now renders sanitized full post bodies inline inside clean post cards with numbered pagination and a **Full Posts / Compact List** toggle while enforcing strict per-board RBAC.
- **Inline Attachment Thumbnails, Lightbox & `<audio>`/`<video>` Playback (`BP-007`):** Post attachments now display clickable image thumbnails wired to the zero-CDN `<dialog>` lightbox modal (`#bw-lightbox`) and native `<audio controls>` / `<video controls>` players when `attachment.view_inline` is granted, backed by HTTP `Range` (`206 Partial Content`) streaming in `/attachments/{id}` while keeping SVG/HTML/binary files strictly forced download + sandboxed CSP.
- **Rich Media & X/Twitter Embeds v2 (`BP-008`):** Upgraded `bw-embeds` to support privacy-enhanced click-to-load YouTube and Vimeo cards (`youtube-nocookie.com` / `player.vimeo.com`, zero external frames loaded until click), theme-native server-cached X/Twitter fallback cards (`plugin.embeds.x_fallback_enabled` in `/admin/plugins`), `<br>`-separated bare URL lines, and historical post backfill (`boardwright maintain backfill-embeds` + `/admin/maintenance`).
- **Who's Online & Tabbed Activity Statistics (`Wave 10`):** Added live 15-minute online presence (`0011_online_presence_and_activity_stats.sql`), spider vs. guest display modes (`hide` / `label`), `hide_online` privacy enforcement, RBAC-filtered `/who`, simultaneous peaks, 5-minute online sampling, all-time monthly & per-board history, 7×24 posting rhythm heatmap, pure-SVG charts, and admin CSV export.

## [1.5.1] - 2026-12-17

### Fixed
- **Profile Settings (`avatar_url`):** Unset `Option::None` fields no longer render literal `"None"` in MiniJinja templates, fixing HTML5 URL validation errors when saving `/settings/profile` without an avatar URL (plus `| default(..., true)` cleanup across nullable admin/mod templates).
- **Avatar Aspect Ratio:** Post and profile avatars (`.bw-author-avatar`) now preserve their natural aspect ratio (`width: auto; height: auto; max-width: 100%; max-height: 120px; object-fit: contain`) instead of forcing cropped square dimensions.
- **Recent Community Activity (14d):** Background worker now runs a 30-day `bw-activity` rollup backfill immediately on startup instead of waiting for the hourly tick, and creating an approved topic or reply refreshes today's daily activity rollup immediately.

### Added / Improved
- **Bot / System Accounts (`users.is_bot`):** Added migration `0010_user_bot_flag.sql` to exclude bot/system accounts from board-index **Newest Member** and human member totals, updated the `--preset cars` sandbox host display name to **Boardwright Bot** (syncing existing demo accounts and historical `author_name_snapshot` labels on re-run), and added inline **Display Name** and **Bot** controls in `/admin/users` (propagating `author_name_snapshot` across topics, posts, and staff notes on both `/admin/users` and `/settings/profile`).
- **Beta Polish Master Spec:** Added `docs/specs/V1_5_BETA_POLISH.md` tracking approved release batches and triaged ideas.

## [1.5.0] - 2026-12-17

### Highlights
- **Core Classic Bulletin-Board Platform (`v1.0`):**
  - 12-crate pure-Rust workspace (`unsafe_code = "forbid"`, zero external CDNs, zero telemetry) powered by Axum, MiniJinja, HTMX, and PostgreSQL (`sqlx`).
  - Multi-theme SSR engine (`themes/default/` Light/Dark + `themes/retro-bbs/` Amber/Green CRT), `site.base_path` subpath routing, 3-tier monotonic cutoff-safe unread tracking, RBAC deny-wins permissions, Private Forum Mode (`allow_guest_access = false`), 3-layer anti-login-hammering, Argon2id + transparent legacy verify-and-rehash, TOTP 2FA, threaded PMs, polls, moderation suite, `LocalBlobStore` + `X-Accel-Redirect` + S3/R2 presigned URLs, background `jobs` runner, first-party plugins (`bw-embeds`, `bw-bookmarks`, `bw-activity`, `bw-reactions`), `extism` sandboxed WASM plugins, and HMAC-SHA256/SHA-512 webhooks.
- **Beyond Classic Ergonomics (`v1.1`):**
  - Threadmarks, Reader Mode (`?reader=1`), Thread Media Gallery (`?gallery=1`), OP-only & in-thread search, cross-device auto-saved drafts, highlight-to-quote, cross-page multi-quote, clipboard paste-to-upload with lossless EXIF/GPS stripping, RBAC-filtered internal backlinks, per-board Q&A Accepted Solutions, pure-Rust WebAuthn Passkeys, per-topic slow mode, static HTML Time Capsule archive export, optional SSE live updates, `Ctrl+K` Command Palette + `j`/`k` navigation, custom `.zip` smiley packs, new-member probation, private staff notes, and self-serve GDPR ZIP export.
- **Post-Quantum Crypto-Agility, Registry & ActivityPub (`v1.2`–`v1.3`):**
  - `v2:` Dual-AEAD Cascade (`XChaCha20-Poly1305` wrapping `AES-256-GCM`) with zero-downtime key rotation (`boardwright maintain rotate-secrets`).
  - Dual-family post-quantum `.bwp` plugin & static Community Center registry signing (FIPS 204 ML-DSA-87 + FIPS 205 SLH-DSA-SHAKE-256f).
  - Opt-in ActivityPub federation bridge with defederation domain blocklists and moderated remote replies (strictly off by default and hard-blocked in Private Forum Mode).
  - Optional Topic Tags (`GET /tags/{slug}`) and `@mention` autocomplete.
- **Power-User Search, 5-Platform Clean-Room Importers & Ops Polish (`v1.4`–`v1.5`):**
  - Structured search operators (`author:`, `board:`, `tag:`, `is:solved`, `has:attachment`, `in:title`, `after:`, `before:`), Saved Searches, RBAC-filtered PostgreSQL FTS + opt-in Meilisearch backend, scheduled announcements, starter topic templates, and scheduled topic auto-lock.
  - Clean-room read-only auditors & importers for **SMF 2.0/2.1** (including `--users-only`, `--dry-run`, `--delta`, `--custom-avatar-dir`, legacy URL redirects, and parity verifier), **phpBB 3.x**, **MyBB 1.8**, **Discourse**, and **XenForo 2.x**.
  - `UNNEST`-batched PostgreSQL bulk loading for posts, PMs, read state, subscriptions, and audit logs, with embedded NUL-byte (`0x00`) sanitization for legacy MySQL text.
  - Clean-room BBCode support for `[member]`, `[youtube]`, `[video]`, `[pdf]`, and `[hide]` alongside full SMF BBCode & Markdown rendering.
  - Synthetic car-community beta sandbox preset (`boardwright dev seed --preset cars`).
  - Unified 11-section admin navigation, `retro-bbs` theme parity, GitHub Actions CI, Docker Compose with optional `--profile meilisearch`, and BuildKit-cached `Dockerfile`.
