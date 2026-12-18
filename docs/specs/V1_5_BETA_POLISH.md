# Boardwright v1.5.x — Beta Polish Master Specification & Backlog

> **Status:** Active  
> **Scope:** Post-v1.5 bug fixes, UX polish, classic-forum parity enhancements, and triaged ideas discovered during live beta testing.  
> **Policy:** All items in this document are clean-room, product-level specifications with zero private community identifiers. Ideas stay in **Ideas / Under Review** until explicitly promoted to **Approved** by the maintainer; no speculative feature code is written before promotion.

---

## Triage & Release Workflow

1. **Intake & Acknowledge:** New beta feedback is sorted into **Confirmed Bug**, **Idea / Enhancement**, or **Question**. Confirmed bugs are acknowledged as logged for a fix; ideas are acknowledged as added to the ideas list for review (no delivery commitment until promoted).
2. **Spec Gate (This Document):** Approved bugs and promoted ideas move into the **Approved** section for the next release batch with clear acceptance criteria.
3. **Batched Implementation & Regression-Test Gate:** Approved items are implemented together on a single release branch (e.g., `beta/v1.5.1`) with mandatory failing-first regression tests (unit/HTTP/DB and, for UI/JS/CSS bugs, Playwright E2E assertions), reviewed as one cohesive diff, and merged to `main`. No confirmed bug ships without a regression test.
4. **Release & Close the Loop:** Shipped builds publish concise changelog notes, and reporters of shipped items receive a follow-up ping to verify the change.

---

## Shipped (`v1.5.1`)

### `BP-001` — Fix Nullable Field Rendering (`Option::None` → Literal `"None"`) in Forms & Tables
- **Type:** Bug (`P2`)
- **Status:** `Shipped (v1.5.1)`
- **Problem:** MiniJinja's `| default('')` only handles `undefined`, not JSON `null` (`Option::None`). On `/settings/profile`, users without an `avatar_url` received `value="None"` inside `<input type="url" name="avatar_url">`, causing HTML5 URL validation to block saving profile edits.
- **Specification:**
  - Pass `sess.user.avatar_url.as_deref().unwrap_or("")` in `settings_profile_get`.
  - Switch nullable `| default(...)` filters across `themes/default/pages/*.html` (`settings_profile`, `admin_users`, `admin_plugins`, `admin_maintenance`, `admin_webhooks`, `mod_bans`, `topic_view`) to `| default(..., true)`.
- **Acceptance Criteria:**
  - `GET /settings/profile` for a user with `avatar_url = NULL` renders `name="avatar_url" value=""` (never `"None"`).
  - Regression assertion added in `crates/bw-web/tests/phase2_pm_poll_profile_tests.rs`.

### `BP-002` — Bot / System Account Flag (`users.is_bot`) & Admin User Display-Name Editing
- **Type:** UX / Admin (`P2`)
- **Status:** `Shipped (v1.5.1)`
- **Problem:** Non-human helper, sandbox, and QA accounts appeared in the board index footer as **Newest Member** and inflated the human member count. Additionally, admins could not rename a user's `display_name` (and sync historical `author_name_snapshot` labels) from `/admin/users`.
- **Specification:**
  - Add migration `0010_user_bot_flag.sql` adding `users.is_bot BOOLEAN NOT NULL DEFAULT FALSE`.
  - Exclude `is_bot = TRUE` rows from `ForumRepo::load_forum_stats` (`total_members`, `newest_member_id`, `newest_member_name`).
  - Rename the `--preset cars` sandbox host display name to **Boardwright Bot**, flag seeded synthetic demo users with `is_bot = TRUE`, and sync existing demo user display names + historical `author_name_snapshot` labels when re-running the seeder.
  - Expose `display_name` and an `is_bot` checkbox in `/admin/users`, and sync `topics.author_name_snapshot`, `posts.author_name_snapshot`, and `staff_notes.author_name_snapshot` in a transaction on both `/admin/users` and `/settings/profile` display-name updates.
- **Acceptance Criteria:**
  - Creating or flagging a bot account never replaces the latest human user in **Newest Member** or increments `total_members`.
  - Renaming a user via `/admin/users` updates both `users.display_name` and existing post/topic author snapshots.
  - Regression test added in `crates/bw-db/tests/db_integration_tests.rs`.

### `BP-003` — Preserve Natural Aspect Ratio on Post & Profile Avatars
- **Type:** Bug / UI (`P2`)
- **Status:** `Shipped (v1.5.1)`
- **Problem:** Fixed square `.bw-author-avatar` dimensions (`84px × 84px` / `72px × 72px` with `object-fit: cover`) cropped non-square imported avatars and upscaled small classic avatars.
- **Specification:**
  - Update `.bw-author-avatar` in `themes/default/assets/theme.css` to `display: block; width: auto; height: auto; max-width: 100%; max-height: 120px; align-self: flex-start; object-fit: contain;`.
  - Update `themes/default/pages/profile.html` avatar image to `max-width: 96px; max-height: 96px;` without fixed square cropping.
- **Acceptance Criteria:**
  - Wide rectangular, tall portrait, small classic, and large square avatars all render uncropped in their native aspect ratio inside the desktop author column and profile header.

### `BP-004` — Startup Backfill & Immediate Refresh for `bw-activity` Daily Rollups
- **Type:** Bug (`P2`)
- **Status:** `Shipped (v1.5.1)`
- **Problem:** The **Recent Community Activity (14d)** panel on the board index stays at `0 Posts / 0 Topics / 0 Avg Daily Authors` on a fresh instance or after new posts because `worker.rs` waits ~60 minutes (`tick_count % 1800`) before its first rollup and `composer_handlers.rs` never refreshes today's rollup when topics or replies are posted.
- **Specification:**
  - Run a 30-day `ActivityRepo::rollup_daily(&state.pool, 30)` backfill once at startup in `run_job_worker_loop`.
  - Trigger a lightweight non-blocking refresh of today's rollup (`ActivityRepo::rollup_daily(&pool, 1)`) whenever an approved topic or reply is created (avoiding request-path latency via a background task or debounced trigger).
  - Verify `plg_activity_daily` counts remain RBAC-filtered by `allowed_board_ids` and exclude soft-deleted/unapproved posts.
- **Acceptance Criteria:**
  - Immediately after starting Boardwright and posting a topic or reply, loading `/` displays accurate non-zero post/topic/author totals in **Recent Community Activity (14d)**.
  - Regression test verifies activity counts update promptly after creating a post without manual admin maintenance trigger.

---

## Shipped (`v1.5.2` — Visual Polish, Profile Posts, Inline Media, Rich Embeds & Wave 10 Activity/Presence)

### `BP-006` — Flagship Tasteful Colorful Dark Mode (`midnight`), `graphite` Scheme & Zero-Noise Nav Badges
- **Type:** UX / Theme (`P2`)
- **Status:** `Shipped (v1.5.2)`
- **Problem:** The default `dark` scheme is monochrome gray, and navigation badges (`PMs`, `Alerts`, `Unread`) display colored `0` circles even when the user has zero unread items.
- **Specification:**
  - Add `midnight` (deep ink-navy canvas, layered slate-indigo surfaces, royal-indigo → deep-teal gradient header, crisp sky-cobalt links, warm amber-gold unread/sticky cues, emerald online/solved status, soft violet staff badges, warm-white body copy) and `graphite` (low-glare neutral charcoal) to `themes/default/theme.toml` (`color_schemes = ["midnight", "auto", "light", "dark", "graphite"]`, `default_color_scheme = "midnight"`).
  - Map `auto` in dark OS mode to `midnight` and light OS mode to `light`.
  - Hide `.bw-nav-badge` pills when count is `0` (`data-count="0"` → hidden via CSS while preserving `#bw-nav-pms`, `#bw-nav-notifs`, `#bw-nav-unread` in the DOM for live SSE updates); render a crisp high-contrast attention pill when count `> 0`.
  - Update `themes/default/assets/app.js` theme switcher and SSE live notification handler to reflect the new schemes and live `0 -> N` badge transitions.
- **Acceptance Criteria:**
  - Default theme renders `midnight` with WCAG AA/AAA text contrast and zero external CDNs.
  - Zero-count nav badges are hidden on initial SSR load and become visible dynamically when count `> 0`.
  - Playwright E2E verifies `midnight`, `graphite`, `light`, and `retro-bbs` on desktop and mobile.

### `BP-005` — Render Full Post Bodies on Member Profile → **Posts** Tab
- **Type:** Feature / Classic Parity (`P2`)
- **Status:** `Shipped (v1.5.2)`
- **Problem:** `/users/{id}-{slug}?tab=posts` currently renders only a one-line link list (`Topic Title in Board · Date`), preventing members from skimming another member's recent posts directly.
- **Specification:**
  - Use `body_html_cache` (already sanitized via `ammonia`) from `UserRepo::list_user_posts`, add `UserRepo::count_user_posts` for numbered pagination (`15` posts/page), and keep strict RBAC filtering (`allowed_board_ids`) and soft-delete/approval checks.
  - Render compact post cards on `?tab=posts` (topic title, board link, timestamp, permalink `#post-{id}`, rendered `.bw-post-body`) with a `?view=full|compact` toggle (default `full`).
- **Acceptance Criteria:**
  - `GET /users/{id}-{slug}?tab=posts` renders sanitized full post bodies with pagination and `?view=compact` support.
  - Restricted-board posts never leak to unauthorized viewers.
  - Regression test added in `crates/bw-web/tests/phase2_pm_poll_profile_tests.rs`.

### `BP-007` — Inline Attachment Thumbnails, Lightbox & `<audio>`/`<video>` Playback Under Posts
- **Type:** Feature / UX (`P2`)
- **Status:** `Shipped (v1.5.2)`
- **Problem:** Under posts in `topic_view.html`, all attachments render as plain download buttons rather than inline photo thumbnails with lightbox zoom or native audio/video players.
- **Specification:**
  - Populate `is_image`, `is_audio`, `is_video`, `mime_type`, `thumbnail_url`, and `can_view_inline` (`attachment.view_inline`) in the topic view attachment model.
  - Support HTTP `Range` (`206 Partial Content`) streaming headers in `/attachments/{id}` for allowlisted safe media (`audio/mpeg`, `audio/ogg`, `audio/wav`, `audio/mp4`, `audio/webm`, `video/mp4`, `video/webm`, `video/ogg`) while keeping SVG/HTML/arbitrary files forced `Content-Disposition: attachment` + `X-Content-Type-Options: nosniff`.
  - Render image attachments as responsive thumbnail cards wired to the zero-CDN `<dialog>` lightbox (`#bw-lightbox`) with keyboard navigation, and audio/video attachments as native `<audio controls>`/`<video controls>` players with download links.
- **Acceptance Criteria:**
  - Image attachments render inline thumbnails + lightbox under posts when `attachment.view_inline` is granted; non-media and unsafe MIME types remain forced downloads.
  - HTTP `Range` requests on video/audio attachments return `206 Partial Content` with valid `Content-Range`.
  - Regression tests added for inline gating, Range serving, and Playwright lightbox interaction.

### `BP-008` — Rich Media & X/Twitter Post Embeds (`bw-embeds` v2) & Historical Backfill
- **Type:** Feature / Plugin (`P2`)
- **Status:** `Shipped (v1.5.2)`
- **Problem:** `bw-embeds` currently emits basic text links for YouTube and plain OpenGraph text cards, lacks X/Twitter fallback card caching, and does not backfill imported historical posts.
- **Specification:**
  - **YouTube:** Privacy-enhanced click-to-load card (`youtube-nocookie.com`) that loads an inline `<iframe>` only upon explicit user click (zero third-party requests on initial page render).
  - **X / Twitter (`x.com`, `twitter.com` status URLs):** SSRF-checked server-side metadata fetch with optional configurable fallback JSON endpoint (`plugin.embeds.x_fallback_enabled`, default `false` until admin enables or `fetch_metadata` is enabled) cached in `plg_embeds_cache.card_json` (author, handle, text, timestamp, media preview metadata) rendered as a theme-native `.bw-embed-x` card matching `midnight`/`dark`/`graphite`/`light`/`retro-bbs` with zero third-party widget scripts.
  - **General HTTPS & Video/Social Links (Vimeo, Reddit, Bluesky, OpenGraph):** SSRF-pinned fetch (4s timeout, 512 KB cap, `ammonia`-sanitized rich card) cached in `plg_embeds_cache`.
  - **Historical Backfill:** Add `boardwright maintain backfill-embeds [--limit N]` CLI command and `/admin/maintenance` trigger to enrich imported posts asynchronously.
- **Acceptance Criteria:**
  - Standalone YouTube, X/Twitter, and OpenGraph URLs render sanitized rich cards cleanly with zero third-party network calls on page load.
  - Private/loopback IPs are SSRF-blocked, hostile metadata is stripped by `ammonia`, and `backfill-embeds` updates eligible posts idempotently.

---

## Shipped (`v1.5.3` — Classic Community Parity Mods)

### `BP-009` — Per-Board 1–5 Star Topic Rating Bar & Search Filter
- **Type:** Feature / Classic Parity (`P2`)
- **Status:** `Shipped (v1.5.3)`
- **Specification:**
  - Migration adding `boards.enable_topic_ratings`, `topic_ratings (topic_id, user_id, rating 1..5)`, and denormalized `topics.rating_avg` / `topics.rating_count`.
  - Interactive CSRF-protected `POST /topics/{id}/rate` control on enabled boards, compact star badge on board topic rows, and `rating:>=N` / `min-rating:N` structured Search operator (`bw-core::search` + PG FTS + `/search` UI).

### `BP-010` — Per-User Login IP Allowlist
- **Type:** Security / Classic Parity (`P2`)
- **Status:** `Shipped (v1.5.3)`
- **Specification:**
  - Migration adding per-user allowed login IP/CIDR entries (`users.allowed_login_cidrs`), editable in `/settings/account` with current-IP display and self-lockout guard.
  - Enforced on password and passkey login against trusted client IP (`client_ip.rs`), audit-logged on rejection, with admin emergency clear in `/admin/users`.

### `BP-011` — Privacy-First Opt-In Composer GIF & Sticker Picker
- **Type:** Feature / UX (`P2`)
- **Status:** `Shipped (v1.5.3)`
- **Specification:**
  - Self-hosted GIF/sticker packs managed under `/admin/fields` (served from `/assets/gifs/{filename}`, zero external calls) plus strictly opt-in admin-configured external search provider (`composer.gif_provider = none|giphy|tenor`, disabled by default) proxied server-side via authenticated `GET /api/gifs/search` so member IPs never contact third-party trackers.
  - Picker button stays hidden when both local packs are empty and external provider is `none`.

### `BP-006b` — Classic Familiarity & Secondary Toolbar Decluttering
- **Type:** UX / Theme (`P2`)
- **Status:** `Shipped (v1.5.3)`
- **Specification:**
  - Group secondary thread tools (Reader Mode, Thread Gallery, in-thread search) into a compact **Thread Tools** disclosure menu while keeping All Posts, OP Only, Reply, and Pagination prominent.

---

## Shipped (`v1.5.4` — SMF Third-Party Mod Importers & Attachment Resilience)

### `BP-012` — Optional Third-Party SMF Mod Table Importers & Attachment Resilience
- **Type:** Migration (`P2`)
- **Status:** `Shipped (v1.5.4)`
- **Specification:**
  - Extend `bw-import` IR and `bw-import-smf` to auto-detect and idempotently import optional third-party SMF tables when present: post reactions (`{prefix}rates_types` + `{prefix}rates` → `plg_reactions_*`), message bookmarks (`{prefix}message_bookmarks` → `plg_bookmarks_items`), topic ratings (`{prefix}topic_ratings` → `topic_ratings`), and optional historical monthly online-peak summaries via a generic CLI flag (`--import-activity-peaks-table`).
  - Tolerate attachment file-size mismatches (record actual file bytes + SHA-256 and emit summary warning) and missing files on disk (log warning without aborting import).

---

## Implemented (`v1.5.5` — Board Visuals, Sub-Board Grid, Last Poster Avatars, Composer & Thread Polish)

### `BP-013` — High-Contrast Board/Topic Status Icons, Unread Row Accent & Sub-Board Index Grid
- **Type:** UX / Theme (`P2`)
- **Status:** `Shipped (v1.5.5)`
- **Problem:**
  - `themes/default/macros/icons.html` renders plain 16×16 `<circle>` SVGs for `unread` and `read` that inherit plain `currentColor` with no `.bw-icon--unread` / `.bw-icon--read` styling in `theme.css`. On dark themes (`midnight`, `dark`, `graphite`), hollow read circles appear bright white and visually compete with unread indicators rather than receding.
  - `theme.css` defines a 3px left unread bar on `.bw-board-row.is-unread` and `.bw-topic-row.is-unread`, but the `<tr>` elements in `board_index.html` and `board_view.html` omit those classes so the bar never renders.
  - Sub-boards on the board index render as inline pills with a 7px dot only when unread (no icon when read, no topic/post counts, and no structured multi-column layout).
- **Specification:**
  - **Board & topic icon contrast:**
    - Upgrade board status icons to a larger (~22–26px) double speech-bubble SVG (distinct from smaller topic icons), keeping ASCII overrides intact in `themes/retro-bbs/macros/icons.html`.
    - Style `.bw-icon--unread` in a high-contrast accent/attention color (with subtle contrast against dark and light schemes) and `.bw-icon--read` in muted low-opacity gray so read boards visually recede.
    - Wire `.bw-board-row` / `.bw-topic-row` (or target `.bw-table tbody tr.is-unread` directly) so the 3px left unread accent bar renders cleanly on unread rows.
    - Keep the Info Center Legend automatically synced via the `icons.icon(...)` macro.
  - **Sub-board index layout & visual symmetry:**
    - Replace the inline sub-board pill strip on `board_index.html` with a labeled **Sub-boards** multi-column responsive CSS grid (`grid-template-columns: repeat(auto-fill, minmax(200px, 1fr))`).
    - Render a matching mini speech-bubble icon on every sub-board (muted when read, highlighted when unread).
    - Extend `SubboardVm` in `crates/bw-web/src/forum_handlers.rs` with `topic_count` and `post_count` and display compact muted `(topics/posts)` counts beside each sub-board link.
    - Evaluate 3-state parent rollup indicator (direct unread vs. sub-board-only unread vs. all read) and optional per-board built-in SVG icon selection in `/admin/boards` as a clean follow-on.
- **Acceptance Criteria:**
  - Unread vs. read boards and sub-boards are immediately distinguishable at a glance across `midnight`, `dark`, `graphite`, `light`, and `retro-bbs` on desktop and mobile.
  - Sub-boards render in a responsive grid with per-sub-board status icons and `(topics/posts)` counts without horizontal overflow on mobile.
  - Regression assertions added for sub-board counts/markup and Playwright visual gallery verification.

### `BP-014` — Last Poster Name on Topic Lists & Compact Mini Avatars in Last Post Columns
- **Type:** UX / Classic Parity (`P2`)
- **Status:** `Shipped (v1.5.5)`
- **Problem:**
  - On `board_view.html` (topic list), the `Last Post` column renders only a timestamp (`last_post_label`) without showing who posted last, forcing users to open threads to see whether someone replied after them or which member weighed in.
  - On `board_index.html`, the `Last Post` column shows the last poster's username in text only, without a compact avatar thumbnail for rapid visual scanning.
- **Specification:**
  - **Topic list last-poster attribution (`board_view.html`):**
    - Fetch `last_post_author_id`, `last_post_author_name` (from post `author_name_snapshot` / user `display_name`), `last_post_author_slug`, and `last_post_author_avatar_url` in the topic list query (batched, zero N+1 queries) and expose them on `TopicRowVm`.
    - Render `by <author>` (linked to `/users/{id}-{slug}` when available) alongside the clickable last-post timestamp in `board_view.html`.
  - **Compact mini avatars (`board_index.html` & `board_view.html`):**
    - Extend `LastPostVm` on `board_index` with `author_avatar_url` and `author_initials` (also batched, zero N+1 queries).
    - Render a compact `28px–32px` circular mini avatar (`object-fit: cover`, `loading="lazy"`) with a clean themed initials fallback badge when no avatar URL is set, paired beside the `Last Post` title/author/time block on desktop; keep mobile rows compact with zero horizontal overflow.
    - Keep `retro-bbs` styling clean and consistent (suppress image avatar chrome in ASCII/retro mode if desired).
- **Acceptance Criteria:**
  - `GET /boards/{id}-{slug}` displays the last poster's name (linked to profile) and timestamp on every topic with posts, plus a mini avatar or initials badge.
  - `GET /` displays a mini avatar or initials badge beside each board's Last Post block with no layout shift or broken images when `avatar_url` is unset.
  - Regression tests cover last-poster attribution (including guest/deleted-author fallback) and Playwright desktop/mobile rendering across themes.

### `BP-015` — Composer Formatting Toolbar, Live Preview, File Picker, Format-Aware Paste & Smiley Picker
- **Type:** Feature / UX (`P1`)
- **Status:** `Shipped (v1.5.5)`
- **Problem:**
  - Both full composer (`composer.html`) and Quick Reply (`topic_view.html`) currently present bare `<textarea>` fields without formatting buttons, live preview, a clickable file-upload button (blocking mobile/touch uploads), or a smiley picker—even though `POST /composer/preview`, `POST /composer/attachments`, and custom smiley packs already exist on the backend.
  - Clipboard image paste and drag-and-drop in `app.js` currently insert Markdown syntax (`![name](/attachments/id)`) unconditionally, even when the user's selected format is `smf_bbcode`, and do not display visual uploaded-attachment thumbnails with remove/insert controls.
- **Specification:**
  - **Formatting toolbar (Markdown & BBCode aware):** Add a compact progressive-enhancement toolbar above the composer textarea (**Bold**, **Italic**, **Strikethrough**, **Link**, **Image**, **Quote**, **Code**, **List**, **Spoiler**, **Smiley**, **GIF/Sticker**) that wraps the current selection using Markdown or BBCode syntax matching the active `body_format` selector (works cleanly without heavy rich-text mutation).
  - **Live server-rendered Preview (`Write | Preview` tab / desktop split toggle):** Wire directly to existing `POST /composer/preview` (CSRF-protected) so users see exact server-sanitized HTML, BBCode, smileys, and embeds before posting.
  - **Effortless uploads & clipboard paste (New Topic, Reply, and Edit Post):**
    - Add a visible **Attach Files / Insert Image** button (`<input type="file" multiple>`) in Quick Reply, New Topic, Reply, and **Edit Post** alongside `Ctrl+V` clipboard paste and drag-and-drop (with clear dropzone highlight feedback while dragging files over the composer).
    - Fix `EditPostForm` and `post_edit_post` in `crates/bw-web/src/composer_handlers.rs` to accept `attachment_ids` (binding newly dragged/pasted/picked draft attachments to the edited post via `MediaRepo::attach_drafts_to_post`) and `remove_attachment_ids` (allowing authors/mods to detach existing attachments during an edit), while rendering existing post attachments in the edit tray.
    - Fix paste/drop/picker insertion to emit format-appropriate syntax (`[img]`/`[url]` in `smf_bbcode`, `![...]`/`[...]` in `markdown`).
    - Render a compact **Uploaded Attachments tray** below the composer showing image thumbnails / file chips with file sizes, upload progress, and one-click **Insert Inline** / **Remove** controls.
  - **Smiley picker popover:** Surface configured smiley packs from `/admin/smileys` in a lightweight zero-CDN popover that inserts smiley codes at the cursor.
- **Acceptance Criteria:**
  - Formatting buttons insert valid Markdown in Markdown mode and valid BBCode in BBCode mode.
  - Clicking **Preview** renders live server output from `POST /composer/preview`.
  - Pasting, dropping, or selecting an image via the file picker works across New Topic, Reply, and **Edit Post** (binding new attachments to the edited post and allowing removal of existing attachments), strips EXIF metadata, shows a thumbnail chip, and inserts format-matched markup.
  - Regression tests + Playwright E2E verify toolbar, preview, file-picker, and edit-post attachment binding flows on desktop and mobile.

### `BP-016` — Board Index Collapsible Categories, Board RSS Links & Sub-Board Activity Rollup
- **Type:** UX / Classic Parity (`P2`)
- **Status:** `Shipped (v1.5.5)`
- **Problem:**
  - `initCategoryCollapse()` is already implemented in `app.js`, but `board_index.html` never renders `[data-bw-collapse-toggle]` buttons and collapsed states are not persisted across reloads.
  - Per-board RSS/Atom feeds (`/boards/{id}/feed`) exist in `feed_handlers.rs` but are not discoverable on board rows or board headers.
  - Parent boards whose activity lives mainly inside sub-boards can show `"0 Topics / No posts yet"` on the index unless sub-board counts and latest post roll up cleanly.
- **Specification:**
  - Render an accessible collapse toggle in each category header on `board_index.html` and persist collapsed category IDs in `localStorage`.
  - Add a subtle RSS icon link on public/accessible board rows (and board view header) pointing to `/boards/{id}/feed`.
  - Roll up accessible descendant sub-board `topic_count`, `post_count`, and newest `last_post` onto parent board display rows on `/` (strictly filtered by `allowed_boards` so restricted sub-board activity never leaks).
- **Acceptance Criteria:**
  - Collapsing a category hides its board rows and persists across page reloads.
  - Board RSS link resolves to a valid RSS/Atom feed; private-forum/restricted-board RBAC remains enforced.
  - Parent board shows accurate rolled-up counts and latest post from accessible sub-boards without leaking restricted children.

### `BP-017` — Topic List Ergonomics (Inline Page Jumps, Sort Controls & Status Indicators)
- **Type:** UX / Classic Parity (`P2`)
- **Status:** `Shipped (v1.5.5)`
- **Problem:**
  - Multi-page topics on `board_view.html` offer no direct page-number jump links (forcing users to open Page 1 first), there are no topic sort controls, and rows do not distinguish topics the viewer has participated in or topics containing polls/attachments.
- **Specification:**
  - **Inline page jumps:** For topics with `> 1` page, render compact inline page links (`[1] [2] … [N]`) beside the topic title.
  - **Sort selector (`?sort=`):** Support `last_post` (default), `newest`, `replies`, `views`, and `rating` (when ratings are enabled), preserving active filter/prefix query params and keeping sticky topics pinned at top.
  - **Row indicators:** Add subtle icons/badges for **Participated** (viewer has posted in the topic; batched query, zero N+1), **Has Poll**, and **Has Attachments**.
- **Acceptance Criteria:**
  - Multi-page topics display accurate page links matching current pagination size.
  - Sorting works cleanly across pagination and respects board RBAC and sticky ordering.
  - Participated, Poll, and Attachment indicators render accurately with batched SQL queries.

### `BP-018` — Thread Reading Polish (1-Click Quote, `OP` Badge, Clean Post Action Popovers & Who's Viewing)
- **Type:** UX / Classic Parity (`P2`)
- **Status:** `Shipped (v1.5.5)`
- **Problem:**
  - Every post currently renders open `<input>` textboxes for Report and (for OP/mods) Threadmarks right in `.bw-post-actions`, creating visual noise.
  - Quoting a single post requires clicking `+ Quote` and then clicking `Insert Quotes (1)` in Quick Reply.
  - Long threads lack an `OP` badge on the topic starter's replies, quick jump-to-top/bottom controls, copy-permalink feedback, and a classic "Who is viewing this board/topic" presence strip.
- **Specification:**
  - Add a **1-click Quote** button (immediately appends quoted post to Quick Reply and focuses it) alongside **+ Multi-Quote**.
  - Render a compact **`OP`** badge on replies authored by the topic starter.
  - Collapse inline **Report** and **Threadmark** text inputs into clean `<details>` / `<dialog>` popovers triggered by compact buttons in `.bw-post-actions`.
  - Add one-click **Copy Link** feedback on `#ordinal` permalinks and subtle **Jump to Bottom / Top** links on multi-post pages.
  - Add an opt-in **"Users viewing this board / topic"** presence strip powered by `PresenceRepo` (respecting `hide_online` and guest display settings).
- **Acceptance Criteria:**
  - Post action footers contain no always-open text inputs while keeping Report and Threadmark submission functional without JS.
  - `OP` badge appears only on posts matching `topic.author_id`.
  - 1-click Quote appends format-appropriate quote syntax and focuses Quick Reply.

---

## Shipped (`v1.5.7` — Default Live Visual Composer & Clean BBCode Labels)

### `BP-022` — Self-Hosted Live Visual Composer Default (`Visual | Source | Preview`)
- **Type:** Feature / UX (`P2`)
- **Status:** `Shipped (v1.5.7)`
- **Problem:** Everyday forum members expect bold, italic, quotes, lists, spoilers, and pasted/uploaded images to render live as they type rather than writing raw `**Markdown**` and switching to a separate Preview tab.
- **Specification:**
  - Bundle a minimal, MIT-licensed, zero-CDN TipTap/ProseMirror visual Markdown editor (`themes/default/assets/visual-editor.js`, reproducibly built from `tools/editor-bundle/` with `esbuild`) with **Visual | Source | Preview** mode tabs across New Topic, Reply, Quick Reply, Edit Post, and Inline Quick-Edit.
  - Default to **Visual** mode for Markdown posts (storing clean serialized Markdown in `posts.body_raw`, never raw HTML), with instant live image preview on paste/drag-and-drop/file upload, active toolbar state indicators, live formatting shortcuts (`Ctrl+B`, `Ctrl+I`), 1-click Quote / Multi-Quote / Smiley / GIF insertion, and a synced per-user **Default Composer Mode** preference (`users.composer_mode = visual | source`) in `/settings/preferences`.
  - **Lossless BBCode Guardrail (`NON_GOALS.md` #4):** When authoring or editing `BBCode` posts, keep the composer cleanly in lossless **Source | Preview** mode (disabling Visual mode with a clear tooltip) so historical BBCode is never silently altered by a visual round-trip.
  - Add `[spoiler]...[/spoiler]` preprocessing in `bw-bbcode`'s Markdown renderer so Markdown and Visual mode spoilers render identically as collapsible `<details class="bw-spoiler">` blocks.
- **Acceptance Criteria:**
  - Opening Quick Reply or New Topic defaults to the live Visual editor (when format is Markdown and user preference is Visual), typing bold/quote/spoiler formats visually in place, and submitting saves clean Markdown that renders identically.
  - Switching `Visual ↔ Source` round-trips Markdown cleanly without data loss, and switching Format to `BBCode` (or editing a BBCode post) locks into lossless Source mode.
  - Zero external CDN requests and full no-JS fallback (`<textarea name="body_raw">`).

### `BP-023` — Clean User-Facing `BBCode` Format Labels
- **Type:** UX / Polish (`P3`)
- **Status:** `Shipped (v1.5.7)`
- **Specification:** Replace all user-facing `"SMF BBCode"` and raw `"smf_bbcode"` strings across admin settings, composer dropdowns, post headers, and revision history with plain **`BBCode`** / **`Markdown`** while keeping the internal database enum value (`smf_bbcode`) untouched for full backward compatibility.

---

## Shipped (`v1.5.6` — Search/Members/Jump Controls, Inline Quick-Edit, Bulk Mod, Posts-per-Page & External Image Mirroring)

### `BP-019` — Search Page Form Controls, Members Directory Sorting/Avatars & Jump-to-Board Footer
- **Type:** UX / Classic Parity (`P2`)
- **Status:** `Shipped (v1.5.6)`
- **Specification:**
  - **Search form controls (`search.html`):** Add collapsible visual filter controls (Board dropdown, Author input, Date range, Title-only checkbox, Sort by Relevance/Newest/Oldest) that map cleanly onto the existing structured search engine alongside operator syntax.
  - **Members directory (`members.html`):** Add mini avatars (with initials fallback), sort options (`Posts`, `Joined`, `Name`, `Last Active`), and a quick `Staff` filter tab.
  - **Jump-to-Board dropdown:** Add a compact RBAC-filtered board jump `<select>` in the footer of `board_view.html` and `topic_view.html`.
- **Acceptance Criteria:**
  - Casual users can filter searches by board, author, and date without memorizing text operators.
  - Members directory sorts cleanly across pages and Jump-to-Board lists only accessible boards.

### `BP-020` — Inline Post Quick-Edit, Bulk Topic Moderation & Posts-per-Page Preference
- **Type:** Feature / Moderation (`P2`)
- **Status:** `Shipped (v1.5.6)`
- **Specification:**
  - **Inline Quick-Edit:** Progressive-enhancement button on editable posts that loads/edits `body_raw` + `edit_reason` in place via existing edit endpoint (falling back cleanly to `/posts/{id}/edit` without JS, preserving `body_format`, and supporting drag-and-drop / clipboard paste / file-picker image uploads).
  - **Bulk Topic Moderation (`board_view.html`):** For users with board moderation permissions, render selection checkboxes on topic rows with a compact bulk action bar (**Lock / Unlock**, **Sticky / Unsticky**, **Move to Board**, **Soft-Delete**), CSRF-protected and fully audit-logged.
  - **Posts-per-Page preference:** Add a user preference (`15` / `25` / `50`, default site setting) in `/settings/preferences` applied to `topic_view` pagination and permalink page calculation.
- **Acceptance Criteria:**
  - Bulk moderation actions enforce per-action RBAC and record audit log entries for every affected topic.
  - Inline Quick-Edit preserves `body_format` and creates post revision records identically to full-page edit.
  - Changing posts-per-page updates topic pagination and `/posts/{id}` redirect page math consistently.

### `BP-021` — Opt-In External Image Mirroring & Local Archive Cache (Anti-Link-Rot)
- **Type:** Feature / Media Resilience (`P2`)
- **Status:** `Shipped (v1.5.6)`
- **Problem:**
  - External `[img]` / Markdown image URLs hosted on third-party services routinely break over time (link rot, hotlink blocks, expired domains), leak member IP addresses to third-party hosts, and trigger mixed-content warnings on legacy `http://` links.
- **Specification:**
  - **Non-destructive architecture:** Never mutate `posts.body_raw`. Store mirrored image blobs in `BlobStore` tracked by a new `external_image_cache` table (`url_hash`, `source_url`, `blob_id`, `content_type`, `byte_size`, `status`, `failure_reason`, `fetched_at`, `last_accessed_at`).
  - **Render-time resolution:** When mirroring is enabled (`media.mirror_external_images = off | mirror_new | mirror_all`, default `off`), rewrite cached external `<img src="...">` URLs in rendered HTML to `/media/external/{url_hash}` (`X-Content-Type-Options: nosniff`, immutable cache headers). If mirroring is off or an image isn't mirrored, fall back to existing `referrerpolicy="no-referrer"` behavior.
  - **Security & storage guardrails:**
    - Reuse strict SSRF-pinned HTTP fetcher (block loopback/private/link-local IPs, cap redirects and timeout).
    - Enforce magic-byte allowlist (JPEG, PNG, WebP, GIF only — reject SVG/HTML/executables), automatic lossless EXIF/GPS stripping, per-image size cap (default `8 MB`), and total external-mirror storage budget cap in `/admin/settings`.
    - Provide domain allowlist/denylist and an Admin purge-by-URL/hash control for takedown/cleanup requests.
  - **Async worker + historical backfill:** Enqueue mirroring asynchronously on post create/edit (zero posting latency) and add `boardwright maintain mirror-external-images [--limit N]` CLI + `/admin/maintenance` trigger to archive surviving external images in imported historical posts.
- **Acceptance Criteria:**
  - SSRF targets (private IPs, localhost, redirect-to-private) and non-image MIME/magic bytes are rejected and recorded safely without crashing workers.
  - Cached external images continue rendering from `/media/external/{url_hash}` even if the origin URL goes offline, while `posts.body_raw` stays untouched.
  - Storage cap and per-image size limits are enforced; admin purge removes the cached blob and reverts/tombstones cleanly.

---

## Cross-Cutting Edge Cases & Implementation Guardrails (`v1.5.5`–`v1.5.6`)

Concrete edge cases identified via codebase audit that MUST be handled and regression-tested alongside `BP-013`–`BP-021`:

1. **BBCode vs. Markdown Attachment Rendering & `POST /composer/preview` Parity (`BP-015`):**
   - `bw-bbcode`'s `render_img` rejects relative URLs (only `https://` / optional `http://`), while `[attach=ID]` requires `ctx.post_attachments` to contain the attachment ID. Bind/load `attachment_ids` (including draft & existing post attachments) into `RenderContext.post_attachments` *before* rendering `body_html_cache` and inside `composer_preview_post`, and pass real site smileys, `base_path`, and `allow_http_images` to preview (currently `composer_preview_post` uses `RenderContext::default()` and `&[]` smileys).
   - Avoid duplicate display when an attachment is already rendered inline (or keep inline + attachment tray behavior predictable and subpath-safe via `base_path`).
2. **Upload Limits, Per-Board Authorization, Dedup Ref-Counting & Orphan Cleanup (`BP-015`):**
   - Raise/configure Axum multipart body limit to match admin-configured max upload size (currently defaults to Axum's 2 MB limit, silently rejecting typical smartphone photos with `400 Bad Request`).
   - Enforce per-file size limit, MIME/extension allowlist, and per-post attachment cap on `POST /composer/attachments`, and verify `attachment.upload` against the *target board* when binding attachments in `new_topic`, `reply`, and `edit_post` (not just "any board").
   - Because `attachment_storage_key` deduplicates by SHA-256 (`AttachmentId(0)`), never delete a blob from `BlobStore` on attachment removal or orphan-draft GC unless zero remaining `attachments` rows reference that `storage_key`.
   - Add periodic background GC in `worker.rs` to purge unattached draft attachments older than 24–48h (while keeping active `post_drafts` attachments alive and restoring draft attachment chips when reopening an autosaved draft).
3. **Drag-and-Drop Composer UX Safety (`BP-015` & `BP-020`):**
   - Trigger dropzone highlight only when `dataTransfer.types` includes `"Files"` (never when dragging selected text inside the textarea), and prevent accidental browser navigation when files drop anywhere on the composer form container.
4. **User Preferences & Multi-Endpoint Pagination Consistency (`BP-014`, `BP-017`, `BP-019`, `BP-020`):**
   - Respect the viewer's `hide_avatars` preference across all new mini-avatar surfaces (`board_index`, `board_view`, `members`).
   - Apply the viewer's `posts_per_page` preference consistently across **all four** places: `topic_view_get`, `post_permalink_get` (`/posts/{id}`), `topic_unread_get` (`/topics/{id}/unread`), and inline multi-page topic jump links on `board_view` (keeping guests on site default for stable canonical URLs).
5. **Deep Sub-Board Rollup, Redirect Boards & Sort Fast-Path (`BP-013`, `BP-016`, `BP-017`):**
   - Walk arbitrary sub-board nesting depth bottom-up (with cycle guard) when rolling up `topic_count`, `post_count`, `has_unread`, and newest `last_post`, strictly restricted to `allowed_boards` so restricted sub-board activity never leaks.
   - Suppress unread indicators, RSS links, and rolled-up stats on redirect boards (`redirect_url IS NOT NULL`).
   - Bypass `board_view_get`'s guest fast-path when `?sort=` is non-default, and keep `is_sticky DESC` pinned first across all sort modes.
6. **1-Click Quote, Inline Quick-Edit & Bulk Mod Security (`BP-018`, `BP-020`):**
   - Strip nested `[quote]` / Markdown `>` blocks when quoting a post (avoiding runaway nested-quote pyramids), emit syntax matching the replier's active `body_format`, and never expose soft-deleted/unapproved post bodies via any quote endpoint.
   - Inline Quick-Edit must re-check `can_edit` (including `edit_grace_seconds` expiry and topic-locked status for non-mods), preserve `body_format` verbatim, record post revisions, and preserve unsaved user text on validation/CSRF errors.
   - Bulk Topic Moderation must re-verify per-action board RBAC for *every* submitted `topic_id` (blocking cross-board ID tampering) and write an audit log entry per affected topic.
7. **External Image Mirroring Security, Private Mode & Cache Invalidation (`BP-021`):**
   - Gate `/media/external/{url_hash}` behind authentication in Private Forum Mode (`allow_guest_access = false`) and emit `Cache-Control: private, no-store` + `Vary: Cookie` (never exempt it like `/assets/`).
   - Store negative-cache failure state with exponential backoff so dead historical URLs are not re-fetched repeatedly; preserve animated GIF/WebP frames during metadata handling; and refresh/invalidate `posts.body_html_cache` (or rewrite at read time) when async mirroring completes so posts immediately switch from external URLs to mirrored copies.

---

## Implemented (`v1.5.8` — Unread Ergonomics, Real-Time SSE Live Experience, Dynamic Presence & Composable Feature Packs)

> **Promoted from:** `IDEA-001` through `IDEA-021`  
> **Execution Milestones:**
> - **Phase 1:** Unread visuals & jump/mark-unread ergonomics (`BP-024` / `IDEA-001`, `BP-025` / `IDEA-002`, `BP-026` / `IDEA-009`)
> - **Phase 2:** SSE bugfixes, hardening, live nav badges, sticky bottom pill, reply-collision warning, click-to-append in place, opt-in auto-append & 3-layer Pause/Resume controls (`BP-027` / `IDEA-003`, `BP-028` / `IDEA-004`, `BP-029` / `IDEA-006`, `BP-030` / `IDEA-013`)
> - **Phase 3:** Cross-tab sync, Alerts/PMs quick-peek popovers, open-thread live lock/edit/delete awareness, relative timestamps, board/unread/PM/reaction/poll live updates, dynamic Who's Online / viewing strips, live staff mod badge & opt-in browser notifications (`BP-031` / `IDEA-008`, `BP-032` / `IDEA-010`, `BP-033` / `IDEA-011`, `BP-034` / `IDEA-012`, `BP-035` / `IDEA-005`, `BP-036` / `IDEA-007`, `BP-037` / `IDEA-014`, `BP-038` / `IDEA-015`)
> - **Phase 4:** Composable `/admin/features` Feature Packs + searchable Individual Features + Active Configuration Summary (`BP-039` / `IDEA-016`)
> - **Phase 5:** Privacy-first guest stats default, AI-friendly CLI scaffolding/packaging/validation/test harness, owner cookbooks & schemas, and declarative forum config (`BP-040`–`BP-044` / `IDEA-017`–`IDEA-021`)

### Phase 1 — Unread Visuals & Jump/Mark-Unread Ergonomics

#### `BP-024` (`IDEA-001`) — Visual "New Posts" Divider, Unread Post Accent & `:target` Arrival Highlight
- **Type:** Feature / UX (`P2`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Render a horizontal **`New posts since your last visit`** divider rule (`.bw-new-posts-divider`) directly above the first `is_new` post on the page when older read posts appear above it (including count label e.g. *"3 new posts below"*), with matching ASCII rule styling in `retro-bbs`.
  - Add `.is-new` to `<article class="bw-post">` (and ignored-post `<details>`) for a 3px left accent bar and subtle header tint, and surface the `New` badge inside `.bw-post-mobile-bar`.
  - Add a brief CSS `:target` arrival highlight animation on `.bw-post:target` / `.bw-ignored-post:target`.
  - Surface a **Jump to First Unread** toolbar button when opening an earlier page of a topic whose unread posts begin on a later page, plus a subtle *"More unread posts on Page N →"* cue at the bottom when unread posts continue past the current page.
- **Acceptance Criteria:**
  - Opening a topic with read + unread posts displays `.bw-new-posts-divider` above the first unread post, `.bw-post.is-new` styling on unread posts, and `New` badge on mobile bars.
  - Opening Page 1 when unread posts start on Page 2 displays the **Jump to First Unread** button; opening a page with unread posts continuing onto the next page displays *"More unread posts on Page N →"*.
  - Works across `midnight`, `light`, `dark`, `graphite`, and `retro-bbs` on desktop and mobile with zero JS required.

#### `BP-025` (`IDEA-002`) — "Mark Unread From Here" Post Action
- **Type:** Feature / UX (`P3`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Add CSRF-protected `POST /topics/{topic_id}/mark-unread` (accepting `post_id`) authenticated and gated by `board.view`.
  - Compute the immediately preceding visible approved post ID in the topic (`0` if marking from the first post) and set `topic_read_state.last_read_post_id = preceding_id` (explicitly bypassing monotonic `GREATEST` for this user-initiated action).
  - Detect when `GREATEST(users.read_cutoff_post_id, COALESCE(board_read_state.mark_read_cutoff_post_id, 0)) >= post_id`: never corrupt global/board cutoffs; instead return a clear notice explaining that a newer global or board-level "Mark Read" cutoff supersedes the post.
  - Redirect non-JSON submissions to the parent board view (preventing immediate re-mark-read upon reloading the topic), and return JSON (`{ ok, clamped_by_cutoff, message, board_url, unread_badge }`) for progressive-enhancement clients.
- **Acceptance Criteria:**
  - Clicking **Mark unread from here** on post #3 rolls `topic_read_state.last_read_post_id` back to post #2 so `/topics/{id}/unread` jumps back to post #3 and the topic appears unread on the board/unread lists.
  - When superseded by a newer global or board cutoff, the response reports `clamped_by_cutoff: true` with an explicit explanation without mutating other topics' read state.

#### `BP-026` (`IDEA-009`) — Per-Topic Unread Post Count (`+N`) & Quick "Mark Read" on `/unread` Rows
- **Type:** Feature / UX (`P2`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Add batched `ReadStateRepo::topic_unread_counts` (zero N+1 queries) returning unread visible post counts per topic (capped at `100` for `99+` display).
  - Render compact `+N` (or `+99+`) badge alongside `New` / `Jump Unread` on `board_view.html` and `unread.html`.
  - Add a 1-click cutoff-safe **Mark read** action per topic row on `/unread` posting `scope=topics`, `topic_ids={id}`, `cutoff_post_id={last_post_id}` to `POST /mark-read` (supporting JSON response for progressive-enhancement row dismissal + BroadcastChannel sync, and full redirect fallback without JS).
- **Acceptance Criteria:**
  - `board_view.html` and `unread.html` render accurate `+N` unread counts per unread topic via a single batched SQL query.
  - Clicking **Mark read** on a single `/unread` row marks only that topic read up to its rendered `last_post_id` without marking newer replies read.

### Phase 2 — SSE Hardening, Live Nav Badges, Sticky Pill, Collision Warning, Click-to-Append & Auto-Load Controls

#### `BP-027` (`IDEA-003`) — Fix Existing SSE Alert Mismatch, Live Nav Badges & Proxy/Visibility Hardening
- **Type:** Confirmed Bug + Hardening (`P2`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Align the SSE alert contract: emit `"user_alert"` with structured JSON (`{ kind, title, url, unread_notifs, unread_pms, unread_topics, mod_queue }`) from `GET /events/stream` and update `#bw-nav-notifs`, `#bw-nav-pms`, `#bw-nav-unread`, and optional tab title prefix `(N) Title`.
  - Include `author_id` on `LiveEvent::TopicReply` (and other actor-triggered events) and suppress self-echo server-side when `viewer_user_id == author_id`.
  - Emit anti-buffering headers (`X-Accel-Buffering: no`, `Cache-Control: no-cache, no-transform`) on `GET /events/stream`.
  - Pause/close `EventSource` on hidden background tabs (after a short grace window) and reconnect cleanly on `visibilitychange`.
  - Enforce Admin kill switch (`live_updates.enabled`) server-side (`GET /events/stream` returns `204` / no stream) and suppress client `data-bw-sse-url` when disabled.
- **Acceptance Criteria:**
  - `GET /events/stream` emits `X-Accel-Buffering: no` and `Cache-Control: no-cache, no-transform`, enforces Private Forum Mode and `board.view`, suppresses self-echo, and delivers `"user_alert"` events that increment `#bw-nav-notifs` / `#bw-nav-pms` / `#bw-nav-unread` live.
  - Disabling `live_updates.enabled` prevents SSE connections cleanly.

#### `BP-028` (`IDEA-004`) — Sticky Bottom Live Reply Pill, Pre-Submit Reply Collision Warning & Click-to-Append In Place
- **Type:** Feature / UX (`P2`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Render a floating sticky bottom pill (`#bw-live-reply-pill`) on topic views showing *"N new replies (latest by Author) — Load"* while reading or composing, paired with inline Pause/Resume controls.
  - Add `GET /topics/{topic_id}/posts/after/{last_post_id}` (RBAC + Private Forum Mode enforced) rendering new approved posts using the shared `partials/post_card.html` partial, honoring viewer `ignored_map`, `hide_avatars`, `hide_signatures`, `mirror_external_images`, and numbered pagination capacity (`eff_posts_per_page - rendered_on_page`).
  - Clicking **Load** on the last unfiltered page appends new `<article class="bw-post is-new">` cards into `#bw-post-list` above Quick Reply, inserts `.bw-new-posts-divider` above the first newly appended post, advances `topic_read_state`, preserves Quick Reply text/Visual editor state, and broadcasts read-state sync.
  - When new replies roll onto `page + 1` (or viewer is on an earlier page / filtered view), switch CTA to *"New replies on Page N+1 →"* linking to `?page=(N+1)#post-{id}` to preserve numbered pagination (`NON_GOALS.md` #5).
  - If the user has unsaved text in Quick Reply when replies arrive, surface a calm inline collision warning above **Post Reply** (*"N new replies were posted while you were typing — Load to review"*) without clearing draft text.
- **Acceptance Criteria:**
  - Clicking **Load** on the last page with remaining page capacity appends sanitized server-rendered post cards in place, keeps Quick Reply draft intact, and advances `topic_read_state`.
  - Replies exceeding `posts_per_page` switch the CTA to a numbered next-page link rather than violating numbered pagination.
  - Pre-submit collision warning appears when composing in Quick Reply and new replies arrive.

#### `BP-029` (`IDEA-006`) — Opt-In "Live Thread" Auto-Append Mode & 3-Layer Pause/Resume Controls
- **Type:** Feature / UX (`P2`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Add migration `0016_v158_live_updates_and_prefs.sql` adding `users.live_updates_mode TEXT NOT NULL DEFAULT 'banner'` (`off | banner | auto`) and `users.desktop_notifications BOOLEAN NOT NULL DEFAULT FALSE`.
  - Expose **Live Updates** selector in `/settings/preferences` (`Off` / `Notify Banners` / `Auto-Load New Replies`), automatically hidden/clamped by admin policy (`live_updates.enabled`, `live_updates.auto_load`).
  - Provide a one-click inline `Live ●` / `Paused ⏸` toggle on the live toolbar/pill (persisted in `sessionStorage`) that pauses live SSE/presence updates immediately and executes a catch-up sync upon resume.
  - Smart automatic pause in `auto` mode: never auto-insert DOM nodes while scrolled away from the bottom (`> 260px`), while an inline Quick-Edit form is open, or while `document.visibilityState === "hidden"` — falling back to the non-intrusive bottom pill.
- **Acceptance Criteria:**
  - Users choosing `Off` open zero `EventSource` connections and zero presence refresh timers.
  - Users choosing `Auto-Load New Replies` auto-append new replies on the last page only when near the bottom, visible, and not quick-editing; otherwise the floating pill queues them cleanly.
  - Inline Pause/Resume works immediately and catches up on resume.

#### `BP-030` (`IDEA-013`) — SSE Sleep/Wake & Connection-Drop Reconnect Catch-Up
- **Type:** Reliability / UX (`P2`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Add lightweight authenticated/RBAC-checked `GET /api/live/catchup` endpoint returning current badge counts (`unread_badge`, `unread_pms_badge`, `unread_notifs_badge`, `mod_queue_badge` for staff) plus optional missed reply count/latest author for `topic_id` after `last_post_id` and missed PM count for `pm_id` after `last_pm_id`.
  - Suppress flicker on normal tab switches or transient blips; show a subtle *"Reconnecting…"* status indicator only when disconnected > 4 seconds while visible; reconnect with exponential backoff + jitter and run one catch-up request upon reconnection or tab wake.
- **Acceptance Criteria:**
  - `GET /api/live/catchup` enforces Private Forum Mode, `board.view`, and PM participant checks, and never exposes staff mod queue counts to non-staff.
  - Reconnect catch-up reconciles missed replies and header badge counts cleanly.

### Phase 3 — Cross-Tab Sync, Popovers, Open-Thread Awareness, Relative Timestamps, Live Activity/Presence/Mod/Desktop Notifs

#### `BP-031` (`IDEA-008`) — Cross-Tab Read-State & Badge Sync (`BroadcastChannel`)
- **Type:** Feature / UX (`P2`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Always-on Core Forum progressive enhancement using same-origin `BroadcastChannel("bw:sync:v1")` (zero server overhead).
  - Reading a topic, marking a topic/board/all read, or clearing alerts/PMs broadcasts to sibling tabs to immediately dim matching `.bw-topic-row[data-topic-id]` / `.bw-board-row[data-board-id]` rows and sync `#bw-nav-unread`, `#bw-nav-notifs`, `#bw-nav-pms`, and `#bw-nav-mod`.
- **Acceptance Criteria:**
  - Marking read or opening a topic in Tab A updates Tab B's row state and header badges immediately without page reload.

#### `BP-032` (`IDEA-010`) — Header Alerts & PMs Quick-Peek Popovers
- **Type:** Feature / UX (`P2`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Enhance `GET /notifications?popover=1` (`partials/notifications_popover.html`) with latest 8 items, unread highlights, relative `<time>`, and a CSRF-protected **Mark all read** button (progressive-enhancement fetch + standard POST fallback).
  - Add `GET /messages?popover=1` (`partials/messages_popover.html`) showing latest 8 PM conversations (unread highlighted, snippet, link to `/messages/{id}` and `/messages/new`).
  - Wire header **Alerts** and **PMs** links with accessible quick-peek popovers (Escape / outside-click dismissal, clean no-JS navigation fallback, zero loss of scroll or Quick Reply state).
- **Acceptance Criteria:**
  - Clicking **Alerts** or **PMs** in the header opens a live quick-peek popover without navigating away from the active thread; **Mark all read** clears the badge and syncs across tabs.
  - Without JS, links navigate directly to `/notifications` and `/messages`.

#### `BP-033` (`IDEA-011`) — Live Open-Thread State Awareness (Topic Locked, Post Edited, Post Soft-Deleted)
- **Type:** Feature / UX (`P2`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Broadcast `TopicLockChanged`, `PostEdited`, and `PostDeleted` events from `mod_handlers.rs` and `composer_handlers.rs` on the active topic SSE stream (suppressing self-echo).
  - Add `GET /posts/{id}/fragment` (RBAC + Private Forum Mode checked) returning refreshed sanitized post body + edit metadata JSON.
  - On `topic_lock`: display inline notice above Quick Reply (*"This topic was just locked — your draft is preserved below"*) while preserving draft content.
  - On `post_edited`: attach a calm *"Edited just now — Refresh post"* chip to `#post-{id}` rather than silently mutating visible text; clicking fetches `/posts/{id}/fragment` and updates the post in place.
  - On `post_deleted`: show a calm *"This post was removed"* banner on `#post-{id}` (or *"This post was restored — Refresh post"* on restore).
- **Acceptance Criteria:**
  - Locking an open topic alerts active readers without destroying Quick Reply drafts.
  - Editing or soft-deleting a visible post displays non-destructive inline chips and refreshes cleanly on click.

#### `BP-034` (`IDEA-012`) — Live Relative Timestamps (`Just now` → `3m ago`)
- **Type:** UX / Polish (`P3`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Upgrade `initLocalTimes()` so `<time datetime="...">` elements within the last 24 hours render crisp relative labels (`Just now`, `3m ago`, `2h ago`) refreshed every 60s while visible, preserving the full localized + UTC timestamp in `title="..."` (and keeping footer `data-bw-local-clock` as full localized timezone clock).
- **Acceptance Criteria:**
  - Recent post/topic timestamps display relative labels with exact full timestamp preserved in `title`, refresh automatically on visible tabs, and apply immediately to live-appended posts.

#### `BP-035` (`IDEA-005`) — Live Board / Unread / Recent Activity Bar, Live PM Threads & Live Reaction/Poll Counts
- **Type:** Feature / UX (`P3`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Broadcast RBAC-filtered `BoardActivity` events on new topics/approved replies; display a calm *"N updated topics — Refresh list"* bar on `/`, `/boards/{id}`, `/unread`, and `/recent` without shifting rows automatically.
  - Broadcast `PmMessage` events to active conversation participants and add `GET /messages/{id}/after/{last_msg_id}` (participant-only RBAC) so `/messages/{id}` streams incoming PMs with click-to-load / opt-in auto-append.
  - Broadcast `ReactionUpdate` (from `reaction_toggle_post`) and `PollUpdate` (from `poll_vote_post`, respecting `hide_results_mode`) on the topic SSE stream to update reaction pill counts and poll vote bars/totals in place.
- **Acceptance Criteria:**
  - Restricted board activity never leaks over SSE to unauthorized viewers.
  - PM live events and `/messages/{id}/after/{last_id}` strictly verify conversation participation and `joined_at_pm_id` fences.
  - Reaction and poll updates reflect live without clobbering hidden poll results.

#### `BP-036` (`IDEA-007`) — Dynamic "Who's Online" & "Users Viewing" Presence Refresh
- **Type:** Feature / UX (`P3`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Support `GET /who?partial=1&filter=...` returning `partials/who_body.html` with summary counts, active table, and *"Updated just now"* timestamp, refreshed every ~40s on visible tabs with shared Pause/Resume and manual Refresh button.
  - Add `GET /api/presence/panel?scope=index|board|topic&id=...` returning refreshed HTML for the Board Index **Users Online** box and Board/Topic **"Viewing this board / topic"** strips on a calm ~50s cadence.
  - **Presence accuracy guardrail:** Exclude `?partial=1` requests and `/api/*` from `auth_middleware.rs` `is_trackable_nav` so idle tabs never artificially extend `last_seen_at`.
  - Enforce `allow_guest_access`, `hide_stats_from_guests`, `board.view`, `hide_online`, and `guest_display_mode` identically to SSR, and honor `live_updates_mode != 'off'`, Pause toggle, and `visibilityState === "visible"`.
- **Acceptance Criteria:**
  - Polling `/who?partial=1` or `/api/presence/panel` does NOT update `online_presence.last_seen_at`.
  - Hidden users (`hide_online = true`), private boards, and guest-hidden settings never leak in partial responses.

#### `BP-037` (`IDEA-014`) — Live Staff Moderation Queue Badge
- **Type:** Feature / Moderation (`P3`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Compute pending mod queue count (`open_reports + unapproved_topics + unapproved_posts + pending_users`) in `load_viewer_context` strictly for staff/admins, rendered as `#bw-nav-mod` zero-noise badge on the **Mod** nav link.
  - Broadcast `LiveEvent::ModQueueUpdate` on new reports, probation/unapproved topics/posts, and pending user approvals, delivered over SSE strictly to staff/admin sessions.
- **Acceptance Criteria:**
  - Staff/admin nav shows live `#bw-nav-mod` badge count; regular members and guests never receive `ModQueueUpdate` events or mod queue counts.

#### `BP-038` (`IDEA-015`) — Strictly Opt-In Browser Desktop Notifications (PMs, `@mentions`, Quotes)
- **Type:** Feature / UX (`P3`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Store opt-in `users.desktop_notifications` (default `false`) in `/settings/preferences` with an explicit **"Enable Browser Notifications"** permission button (strictly NEVER requesting `Notification.requestPermission()` on page load per `NON_GOALS.md` #8).
  - Fire native `new Notification(...)` only when user opted in, browser permission is `"granted"`, tab is hidden, admin allows `live_updates.desktop_notifications`, and the SSE event is a high-signal personal event (`pm`, `mention`, `quote`).
- **Acceptance Criteria:**
  - Zero permission prompts on page load; toggling opt-in in preferences persists cleanly and is hidden when admin disables desktop notifications or live updates.

### Phase 4 — Composable Feature Packs & Searchable Individual Features Manager

#### `BP-039` (`IDEA-016`) — Composable "Feature Packs" + Searchable "Individual Features" Admin Manager (`/admin/features`)
- **Type:** Architecture / Admin UX (`P2`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Define pure domain catalog in `bw-core::features` with **Core Forum** (always on), **6 Composable Feature Packs** (*Live & Dynamic Experience*, *Rich Media & Visual Authoring*, *Community Engagement*, *Long-Form & Q&A Knowledge Base*, *Private & High-Security Community*, *Federation & External Integrations*), and grouped coarse-grained **Individual Features** backed by `settings` JSONB keys + first-party plugin switches (`plugin.embeds.enabled`, `plugin.bookmarks.enabled`, `plugin.activity.enabled`, `plugin.reactions.enabled`).
  - Build `/admin/features` (`GET` + CSRF-protected `POST`, admin-only, linked in `admin_nav.html`, `/admin` dashboard, and Command Palette) with:
    - **Tab 1 — Feature Packs:** Composable checkbox cards with included + optional sub-feature breakdown.
    - **Tab 2 — Individual Features:** Instant live search (`Search features...`) over grouped feature toggles showing pack membership vs. individual override status.
    - **Right Sidebar — Active Configuration Summary:** Collapsible tree of Core Forum, Active Feature Packs, Individual Overrides, and real-time **Impact & Conflict Callouts** (outbound network fetches, Private Forum Mode vs. ActivityPub Federation block, live-updates dependency notes).
  - Enforce **non-destructive toggles** (disabling hides UI and gates routes without deleting DB data) and **3-tier precedence (`Admin Feature Policy → Board Override → User Preference`)**, automatically hiding user preferences for disabled features (e.g. Visual Composer mode, Live Updates mode, Desktop Notifications, Login IP Allowlist).
- **Acceptance Criteria:**
  - Toggling packs or individual features on `/admin/features` persists atomically to `settings` + plugin toggles, updates the Active Configuration Summary, records an audit log entry, and enforces 3-tier gating immediately across UI, routes, and `/settings/*` without deleting data.
  - Conflict detector flags Private Forum Mode + ActivityPub Federation and outbound network dependencies accurately.
  - Works cleanly on desktop and mobile and submits without JS.

### Phase 5 — Privacy-First Default, AI-Friendly Extension CLI, Cookbooks, Schemas & Declarative Config

#### `BP-040` (`IDEA-017`) — Plugin & Theme Scaffolding and Packaging CLI (`init` / `pack` / `sign`)
- **Type:** Developer / Owner Ergonomics (`P2`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Add `boardwright plugin init <id> [--out-dir <dir>] [--lang rust|js|go]` scaffolding a clean starter WASM plugin (`plugin.toml`, language-specific source implementing `bw_render_slot` / `bw_before_post_create`, build instructions, and tailored `AGENTS.md`).
  - Add `boardwright plugin pack <dir> [--out <file.bwp>] [--mldsa87-key <path>] [--slhdsa256f-key <path>]` validating `plugin.toml` + `plugin.wasm`, generating deterministic `MANIFEST.sha256`, optionally signing with FIPS 204 ML-DSA-87 and/or FIPS 205 SLH-DSA-SHAKE-256f, and writing a valid `.bwp` zip archive verifiable by `boardwright plugin verify`.
  - Add `boardwright theme init <id> [--out-dir <dir>] [--extends default]` scaffolding a disk-overridable child theme (`theme.toml`, `assets/theme.css` overriding `--bw-*` semantic tokens with zero CDNs, optional template override stub, and tailored `AGENTS.md`).
- **Acceptance Criteria:**
  - `plugin init`, `plugin pack` (unsigned, ML-DSA-87 signed, dual PQ signed), and `theme init` all succeed and produce artifacts verified cleanly by `plugin verify` and `theme validate`.
  - Invalid IDs or path-traversal attempts are rejected cleanly with non-zero exit codes.

#### `BP-041` (`IDEA-018`) — Deterministic Local Validators & WASM Sandbox Test Harness (`validate` / `test`)
- **Type:** Developer / Owner Ergonomics (`P2`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Add `boardwright theme validate <dir> [--themes-dir <dir>]`: validates `theme.toml`, checks `extends` inheritance, compiles every overridden MiniJinja template for syntax errors, warns when overridden templates omit expected `data-bw-*` progressive-enhancement hooks, and fails on external CDN `<script>` / `<link>` / `@import` URLs.
  - Add `boardwright plugin test <dir|bwp> [--hook all|render_slot|before_post_create|before_user_register|on_post_rendered|on_event]`: executes the plugin inside the real `extism` sandbox against synthetic payloads, printing execution time, sanitized `ammonia` output, and capability/trap diagnostics.
  - Add `boardwright config validate <boardwright.toml> [--require-secrets]`: parses TOML + env overrides and runs `AppConfig::validate`, reporting actionable errors without booting the server.
- **Acceptance Criteria:**
  - `theme validate` passes on `themes/default` and `themes/retro-bbs`, fails on broken MiniJinja syntax or external CDN URLs, and warns on missing `data-bw-*` hooks.
  - `plugin test` runs real WASM bytes (from a directory or `.bwp` bundle) through `WasmPluginAdapter` and verifies `ammonia` HTML sanitization and timeout/trap reporting.
  - `config validate` passes on valid TOML and exits non-zero on invalid `server.bind`, proxy CIDRs, or missing required secrets when `--require-secrets` is set.

#### `BP-042` (`IDEA-019`) — Owner-Facing Extension Cookbooks, Embedded Starter `AGENTS.md` & Machine-Readable Schemas
- **Type:** Documentation / AI-Friendliness (`P2`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Add concise owner-facing guides: `docs/THEME_AUTHORING.md` (inheritance, `--bw-*` tokens, `data-bw-*` hooks, no-CDN rule), `docs/PLUGIN_SDK.md` (`plugin.toml`, Extism ABI, all 11 `UiSlot` names, `ModerationDecision` / `DomainEvent` JSON contracts, PQ `.bwp` signing), and `docs/WEBHOOKS.md` (event list, envelope JSON, `X-Boardwright-Signature` / `X-Boardwright-Signature-512` verification examples).
  - Embed tailored, self-contained `AGENTS.md` files inside folders created by `boardwright plugin init` and `boardwright theme init`.
  - Add `boardwright schema <config|plugin|theme|features>` outputting authoritative JSON Schema (Draft 2020-12) documents directly from the binary (including the live `bw-core::features` catalog).
- **Acceptance Criteria:**
  - `boardwright schema {config,plugin,theme,features}` emits valid JSON Schema documents to stdout.
  - All three owner-facing guides are concise, clean-room, and accurate against the live codebase.

#### `BP-043` (`IDEA-020`) — Declarative Forum Configuration (`boardwright config export` / `apply --dry-run`)
- **Type:** Ops / Admin Automation (`P3`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Add `boardwright config export --database-url <URL> [--out <file.toml>]` exporting non-secret forum structure (categories, boards, permission profiles + board/global rules, topic prefixes, and non-secret `settings` / feature flags) to clean declarative TOML (strictly excluding users, passwords, sessions, TOTP/webhook secrets, and private keys).
  - Add `boardwright config apply <file.toml> --database-url <URL> [--dry-run]` computing a deterministic diff (creates/updates for categories, boards, permission profiles, topic prefixes, and settings), printing the diff, and when `--dry-run` is not set applying changes idempotently in a PostgreSQL transaction with an `audit_log` entry (`config.apply`).
- **Acceptance Criteria:**
  - Exporting, modifying a setting/category/board/prefix in the TOML file, running `--dry-run` (verifying zero DB mutations), and applying updates the DB idempotently and records an audit log entry.
  - Re-applying the same file reports zero pending changes.
  - Zero user credentials, sessions, or encrypted secrets appear in exported output.

#### `BP-044` (`IDEA-021`) — Privacy-First Default: Enable `site.hide_stats_from_guests` by Default
- **Type:** Privacy / Defaults (`P2`)
- **Status:** `Implemented (v1.5.8)`
- **Specification:**
  - Change `SiteSettings::default().hide_stats_from_guests` from `false` to `true` in `crates/bw-db/src/settings.rs`, update `FEATURE_CATALOG` default in `crates/bw-core/src/features.rs` and `docs/specs/DATABASE_SCHEMA.md`.
  - Keep explicit saved database rows (`site.hide_stats_from_guests = false`) fully respected on existing installations.
  - Update affected tests to explicitly set `site.hide_stats_from_guests = false` where testing public guest stats, and add a regression test verifying fresh instances hide stats/online presence/activity from unauthenticated guests by default.
- **Acceptance Criteria:**
  - A fresh Boardwright database without a `site.hide_stats_from_guests` row hides Info Center stats, Who's Online, Users Viewing strips, and `/plugins/activity` from unauthenticated guests.
  - Setting `site.hide_stats_from_guests = false` in `settings` restores public guest visibility.

---

## Cross-Cutting Edge Cases & Implementation Guardrails (`v1.5.8`)

1. **Mark Unread From Here vs. Monotonic Read Cutoffs (`BP-025`):** Never lower `users.read_cutoff_post_id` or `board_read_state.mark_read_cutoff_post_id` when marking a single post unread; explicitly surface when a newer global/board cutoff supersedes the chosen post, and redirect non-JSON requests to the parent board so reloading the topic does not immediately re-advance `topic_read_state`.
2. **SSE Proxy Buffering, Self-Echo & Private Forum Mode (`BP-027`, `BP-030`, `BP-035`, `BP-037`):** Always emit `X-Accel-Buffering: no` and `Cache-Control: no-cache, no-transform`; keep `/events/stream` and `/api/live/catchup` behind Layer-1 `PrivateForumGuard`; verify `board.view` / PM participation / staff RBAC before delivering any event; suppress self-echo via `actor_id` / `author_id`.
3. **Numbered Pagination & Quick Reply Draft Integrity (`BP-028`, `BP-029`, `BP-033`):** Click-to-append and opt-in auto-load ONLY append on the last unfiltered page up to `eff_posts_per_page`; overflow replies switch to a numbered next-page link (`NON_GOALS.md` #5). Appending posts or receiving a live `topic_lock` event must never clear unsaved Quick Reply textarea or TipTap Visual editor state.
4. **Idle-Tab Presence Accuracy & Privacy (`BP-036`):** Exclude `?partial=1` and `/api/*` requests from `auth_middleware.rs` `is_trackable_nav` so background refreshes on `/who`, `/`, boards, and topics never extend `last_seen_at`; enforce `hide_online`, `hide_stats_from_guests`, `guest_display_mode`, and `allowed_boards` identically across SSR and partial endpoints.
5. **No Dark-Pattern Prompts & Zero CDNs (`BP-038`, `BP-039`):** Browser Notifications are strictly opt-in from `/settings/preferences` and never prompt on page load; all new CSS/JS/SVGs are 100% self-hosted with `retro-bbs` theme parity and graceful no-JS form fallbacks.

---

## Ideas / Under Review (Not Committed Yet)

> *(Previous `IDEA-001`–`IDEA-021` items were promoted and shipped in `v1.5.8` as `BP-024`–`BP-044` above. Optional out-of-core plugin ideas live in the separate [PLUGIN_IDEAS.md](PLUGIN_IDEAS.md) work list.)*

### `IDEA-022` — Full Threadiverse ActivityPub Alignment (`FEP-1b12` Group `Announce` & `FEP-7888` Thread Context)
- **Type:** Federation / Interoperability (`P3`)
- **Status:** `Under Review`
- **Problem:** Boardwright already exposes opt-in per-board ActivityPub `Group` actors and moderated remote replies, but full cross-platform forum interoperability with NodeBB, Discourse, Lemmy, and PieFed relies on the newer Threadiverse FEPs (`FEP-1b12` group `Announce` wrapping and `FEP-7888` canonical topic `context` collections).
- **Proposed Scope:**
  - Emit `FEP-1b12`-compliant `Announce` activities from board `Group` actors for new topics/replies on public federated boards and expose `FEP-7888` `context` collection URLs per topic so remote Threadiverse servers (and `Bridgy Fed` bridges) preserve full thread structure cleanly.
  - Keep federation strictly opt-in, disabled by default, hard-blocked in Private Forum Mode or restricted boards, and gated via `/admin/features` (`Federation & External Integrations` pack).

### `IDEA-023` — Opt-In "Subscribed Federated Board" (Allowlisted Remote `Group` Actor Mirror)
- **Type:** Federation / Feature (`P3`)
- **Status:** `Under Review`
- **Problem:** New public forums face a cold-start problem, sister communities sometimes want to share a common announcements/classifieds board without merging servers, and self-hosters may want a clean chronological classic-forum view of curated external Threadiverse communities.
- **Proposed Scope:**
  - Allow admins to optionally subscribe a specific Boardwright board to one or more explicitly allowlisted remote ActivityPub `Group` actors (e.g., another Boardwright, NodeBB, Discourse, or Lemmy community).
  - Render ingested discussions inside Boardwright's classic chronological numbered-page UI with a clear **`Federated`** / remote-origin badge, full PostgreSQL FTS search, and cutoff-safe unread tracking.
  - **Safety & operational guardrails:**
    - Strictly admin-allowlisted actors/domains only (never an open Fediverse firehose); honor existing `ap_domain_blocks` (`suspend`/`silence`).
    - Default to read-only or local-replies-only mode (optional per-board opt-in for federating local replies back).
    - Enforce per-board rate limits, remote-topic retention/pruning caps (preventing unbounded DB/FTS bloat), `ammonia` sanitization, and external-image mirroring disabled for untrusted remote posts by default.

### `IDEA-024` — Moved to [PLUGIN_IDEAS.md](PLUGIN_IDEAS.md) (`PLG-001` & `PLG-002`)
- **Status:** `Moved to Plugin Backlog`
- **Details:** RSS/Atom-to-Board feed importer and Bluesky/ATProto outbound cross-poster are tracked out-of-core in [PLUGIN_IDEAS.md](PLUGIN_IDEAS.md) as `PLG-001` and `PLG-002`.

### `IDEA-025` — Privacy-First Rich Video, Audio & Social Embeds v3 (Two-Click Facades & Local Cached Thumbnails)
- **Type:** Feature / Privacy / Media (`P2`)
- **Status:** `Under Review`
- **Problem:**
  - `bw-embeds` currently renders hardcoded placeholder text for YouTube/Vimeo (no real title, channel name, thumbnail poster, or `?t=` start-time preservation, and YouTube's footer link points to `/embed/{id}` instead of `/watch?v={id}`).
  - Embed cards currently show zero thumbnails (`og:image`, video posters, or X/Bluesky images), and major platforms (**Twitch**, **Streamable**, **PeerTube/Odysee/Rumble**, **SoundCloud/Spotify/Bandcamp**, **Bluesky**, **Reddit**, **Mastodon**) lack dedicated rich-card or click-to-load player support.
  - Directly hotlinking third-party thumbnails (e.g., `i.ytimg.com`, `pbs.twimg.com`) would leak reader IPs to third parties on page load, undermining Boardwright's privacy-first click-to-load model.
- **Proposed Scope:**
  - **Strict zero-third-party-request page load (Two-Click Facade):** Never load external iframes, widget scripts, or hotlinked third-party thumbnails on page render; external domains are contacted by the reader's browser *only* after an explicit click, with a clear label showing which external host will load (e.g., *"Click to load player from youtube-nocookie.com"*).
  - **Server-cached local thumbnails (`/media/embeds/{hash}`), on by default with owner controls:**
    - Expose an admin mode setting (`plugin.embeds.mode`, also surfaced in `/admin/features` under *Rich Media & Visual Authoring*):
      - **`cached_thumbnails` (default):** Server fetches oEmbed/OpenGraph metadata + poster/preview image via the SSRF-pinned HTTP client, verifies raster magic bytes, strips EXIF/metadata, downscales/compresses to a compact thumbnail (e.g., max `640px` wide, ~20–50 KB) in `BlobStore` (SHA-256 deduplicated, gated by Private Forum Mode auth), and serves from Boardwright's own origin—bounded by a configurable **thumbnail cache budget** (e.g., default `256 MB`, holding thousands of thumbnails) with **automatic LRU eviction** so disk usage stays strictly capped.
      - **`text_only` (zero image storage):** Caches titles, authors, and excerpts while storing zero thumbnail blobs on disk (ideal for low-storage hosts).
      - **`offline` (zero outbound server HTTP):** Renders clean CSS-only click-to-load facades for recognized video/social URLs using URL parsing alone with zero server egress.
    - Keep `BP-021` full-size `[img]` mirroring strictly separate (still opt-in / `off` by default) since full external images are much larger than standardized embed thumbnails.
  - **YouTube & Vimeo upgrades:** Fetch & cache real video title, channel/author, and local poster thumbnail; preserve `?t=` / `#t=` start timestamps on click-to-load; fix YouTube's external footer link to canonical `https://www.youtube.com/watch?v={id}`.
  - **Expanded Video & Audio click-to-load providers:** Add privacy-first click-to-load facades for **Twitch** (clips/VODs/channels), **Streamable**, **PeerTube / Odysee / Rumble**, **Dailymotion**, and audio players (**SoundCloud**, **Spotify**, **Bandcamp**), with an admin-configurable provider allowlist in `/admin/features` / `/admin/settings`.
  - **Expanded Social cards:**
    - Native theme-matched cached cards (zero third-party scripts) for **Bluesky** (`public.api.bsky.app`), **Reddit**, **Mastodon / Fediverse**, alongside enhanced **X / Twitter** cards (with local cached photo previews).
    - For scraper-hostile platforms (**Instagram**, **TikTok**, **Facebook**, **Threads**), render clean branded link cards by default, with strictly opt-in admin control if an owner chooses to allow click-to-load official iframes.

### `IDEA-026` — Legacy `[youtube]` / `[media]` BBCode Tag Normalization to Privacy-First Embed Facades
- **Type:** Migration / Classic Parity (`P3`)
- **Status:** `Under Review`
- **Problem:** Posts imported from SMF, phpBB, MyBB, and XenForo frequently wrap video/social links inside legacy mod tags like `[youtube]ID[/youtube]`, `[vimeo]ID[/vimeo]`, or `[media=youtube]ID[/media]` rather than standalone bare URLs.
- **Proposed Scope:**
  - Recognize common legacy video/media BBCode tags during rendering/backfill (without mutating `posts.body_raw`, preserving `NON_GOALS.md` #4) and render them through the same click-to-load `.bw-embed-card` privacy facade pipeline as standalone URLs.

### `IDEA-027` — External Object Storage CLI Parity, Local ↔ S3/R2 Migration Tool & Admin Diagnostics
- **Type:** Ops / Storage (`P2`)
- **Status:** `Under Review`
- **Problem:** Boardwright's web server already supports S3-compatible external object storage (`S3BlobStore` for Cloudflare R2, AWS S3, Backblaze B2, Wasabi, Garage, VersityGW) with short-lived RBAC-preserving presigned redirects, but CLI commands (`import`, `maintain mirror-external-images`, `archive export`) currently hardcode `LocalBlobStore`, there is no built-in Local ↔ S3 migration/verify tool, and `/admin/maintenance` lacks storage health/footprint diagnostics.
- **Proposed Scope:**
  - **CLI `BlobStore` parity:** Wire `import {smf,phpbb,mybb,discourse,xenforo}`, `maintain mirror-external-images`, and `archive export` in `bw-cli` through a shared storage builder that honors the configured `LocalBlobStore` or `S3BlobStore` from `boardwright.toml`.
  - **Storage Migration & Verification CLI:** Add `boardwright storage migrate --from local|s3 --to s3|local [--dry-run] [--verify]` and `boardwright storage verify` to copy and SHA-256-verify all referenced attachments, avatars, smileys, GIFs, mirrored images, and embed thumbnails across backends with zero broken links.
  - **Admin Storage Diagnostics (`/admin/maintenance`):** Display active backend (`Local` vs. `S3/R2`), read-only bucket/directory connectivity check (never displaying credentials), and byte-size breakdown by category (attachments, avatars, mirrored external images, embed thumbnails).
  - **Presigned redirect parity:** Extend optional short-lived RBAC-preserving `presign_get` offloading cleanly across avatars, `/media/external/*`, and `/media/embeds/*` (respecting Private Forum Mode auth).

### `IDEA-028` — Unified Admin Control Tower (Subsystem Stats, Health Checks & Operator Controls)
- **Type:** Ops / Admin UX (`P2`)
- **Status:** `Under Review`
- **Problem:** `/admin/maintenance` already surfaces jobs queue counts, activity sampler health, and external image mirror stats, but lacks unified visibility and safe operator actions across storage, embed caches, live SSE connections, dead-letter jobs, SMTP testing, search health, and federation—and `admin_maintenance.html` still uses a hardcoded old nav bar instead of `partials/admin_nav.html`.
- **Proposed Scope:**
  - Establish an explicit **Admin Observability Contract**: every subsystem consuming disk, background jobs, outbound HTTP, or live connections surfaces stats, health status, and safe operator actions (test, retry, purge, prune) on `/admin/maintenance` (switching `admin_maintenance.html` to `partials/admin_nav.html`).
  - **Storage & Media Breakdown Card:** Active backend (`Local` vs. `S3/R2`), 1-click **Test Storage Connection** (never exposing credentials), byte/object breakdown by category (*Attachments · Avatars · Mirrored Images · Embed Thumbnails · Smileys/GIFs · Data Exports*), and **Prune Orphan Blobs**.
  - **Embed & Thumbnail Cache Card (paired with `IDEA-025`):** Cached count by provider, thumbnail cache MB vs. budget, failed/blocked count, and 1-click **Purge / Re-fetch URL**.
  - **Live SSE & Presence Card:** Active SSE subscribers, lagged/dropped broadcast events, active `live_updates` mode, and active presence rows.
  - **Jobs & SMTP Operator Controls:** Add **Retry Dead Jobs**, **Prune Dead/Completed Jobs**, and **Send Test Email** (to the signed-in admin's address) on `/admin/maintenance`.
  - **Federation & Search Health Cards (shown when enabled):** Active followers, subscribed boards, recent `ap.deliver` errors, and PostgreSQL FTS / Meilisearch sync reachability.

### `IDEA-029` — PostgreSQL DB Maintenance, Health Diagnostics & Configurable Scheduled Jobs
- **Type:** Ops / Database Reliability (`P2`)
- **Status:** `Under Review`
- **Problem:** Background maintenance in `crates/bw-web/src/worker.rs` currently runs via hardcoded `tick_count` intervals (60s / 5m / 1h) with no admin UI showing last-run status, next run, errors, or configurable schedules, and lacks routine PostgreSQL table/bloat health visibility and retention pruning for completed jobs, expired exports, and cache budgets.
- **Proposed Scope:**
  - **Scheduled Maintenance Registry (`scheduled_tasks` table + Admin UI in `/admin/maintenance`):**
    - Replace opaque hardcoded timers with a visible, PostgreSQL-backed schedule registry (coordinated safely via `FOR UPDATE SKIP LOCKED` / advisory lock so multi-instance setups never double-run a job).
    - Display every recurring maintenance job in `/admin/maintenance` with **Enable/Disable toggle**, **Cadence selector** (e.g., hourly / daily / weekly / custom interval), **Last Run**, **Duration**, **Status/Error**, **Next Run**, and a **Run Now** button (all audit-logged).
  - **PostgreSQL DB Health & Safe Maintenance Tools:**
    - Surface DB version, total DB size (`pg_database_size`), connection pool stats (`active / idle / max`), largest tables + index sizes (`pg_total_relation_size`), dead-tuple counts, and last autovacuum/autoanalyze timestamps.
    - Provide safe, non-blocking maintenance tasks (`ANALYZE` on high-churn tables, optional non-locking `VACUUM ANALYZE`—explicitly never `VACUUM FULL`—and counter/sequence drift verification).
  - **Built-In Scheduled Retention & Hygiene Jobs:**
    - Prune completed/dead `jobs` rows older than configurable retention (e.g., 14d completed / 30d dead).
    - Prune expired self-serve ZIP data exports (and remove their blobs from `BlobStore`), expired sessions/WebAuthn challenges/drafts/orphan draft attachments, and stale `auth_lockouts`.
    - Enforce LRU cache budgets on mirrored external images (`BP-021`) and embed thumbnails (`IDEA-025`), plus retention caps on subscribed federated boards (`IDEA-023`).
    - Strictly opt-in (off by default) scheduled purge of old read notifications and aged soft-deleted Recycle Bin items.

### `IDEA-030` — Admin Navigation Parity & Quick Admin UI Bug Fixes
- **Type:** Bug / Admin UX (`P2`)
- **Status:** `Under Review`
- **Problem:**
  - Five admin templates (`admin_users.html`, `admin_permissions.html`, `admin_themes.html`, `admin_webhooks.html`, `admin_maintenance.html`) still render hardcoded old nav bars instead of `partials/admin_nav.html`, hiding newer admin sections (**Feature Packs**, **Announcements**, and on three pages **Webhooks** / **Maintenance**).
  - On `/admin/boards`, topic-prefix checkboxes omit `checked` state for already-assigned prefixes, risking accidental prefix wipes on save.
  - On `/admin/themes`, `theme_default_color_scheme` is a free-text `<input>` instead of a validated dropdown of the selected theme's schemes.
- **Proposed Scope:**
  - Standardize all 12 admin templates onto `partials/admin_nav.html` with accurate `admin_tab` highlighting.
  - Load and pre-check currently assigned prefixes per board on `/admin/boards`.
  - Replace the free-text scheme field on `/admin/themes` with a theme-aware `<select>` populated from `ThemeRegistry` (validated server-side on submit).

### `IDEA-031` — Complete Admin CRUD: Boards/Categories, Permissions Matrix, Users, Reactions & Announcements
- **Type:** Feature / Admin UX (`P2`)
- **Status:** `Under Review`
- **Problem:** Several admin entities can currently be created but not fully edited, inspected, or deleted from the web UI (categories, sub-boards/redirect boards, board moderators, groups/profiles, secondary user groups, reactions, and announcements), and permissions can only be set one key at a time via dropdowns.
- **Proposed Scope:**
  - **Categories & Boards (`/admin/boards`):** Add category rename/reorder/delete (guarding non-empty categories), sub-board creation & re-parenting (`parent_board_id` with cycle check), redirect board URL (`redirect_url`), safe board delete/move-topics flow, and a visible list of assigned board moderators with **Remove** buttons.
  - **Groups & Permissions Matrix (`/admin/permissions`):** Add group edit/delete (name, badge color, `min_posts` rank threshold, `is_staff`, `is_admin`, `require_2fa`, protecting system groups), permission profile rename/delete, and a visual **Allow / Deny / Inherit Matrix** table per group/profile so admins can inspect and batch-save permissions cleanly.
  - **Users (`/admin/users`):** Add filter tabs (*All · Pending Approval · Staff · Bots · Deactivated*), pagination, secondary group (`user_groups`) management, 2FA/Passkey status & Last Active indicators, **Force Logout All Sessions**, and admin-initiated password reset trigger (all audit-logged).
  - **Fields, Prefixes, Smileys & Reactions (`/admin/fields`) & Announcements (`/admin/announcements`):** Add inline edit/toggle/delete controls for reactions (`bw-reactions`), smiley `<img>` previews, prefix color previews + edit, and edit support for existing announcements.

### `IDEA-032` — Admin Maintenance Mode Gate, Upload Limits Policy UI & Anti-Spam Q&A / Email-Domain Blocklist
- **Type:** Feature / Security & Ops (`P2`)
- **Status:** `Under Review`
- **Problem:** Forum owners currently lack a web toggle to put the forum temporarily offline for maintenance, cannot tune upload/attachment size & extension policies from `/admin/settings`, and have no web UI to configure built-in zero-CAPTCHA registration Q&A challenges (`NON_GOALS.md` #7) or disposable email-domain blocklists.
- **Proposed Scope:**
  - **Maintenance Mode (`site.maintenance_mode` + `site.maintenance_message`):** Admin-only toggle that returns a clean `503 Service Unavailable` maintenance page (`Retry-After`) to guests and regular members while keeping `/login`, `/healthz`, `/readyz`, and all routes accessible to signed-in admins (with a prominent top admin banner warning *"Maintenance Mode Active"*).
  - **Upload & Attachment Policy UI:** Expose configurable max upload size (MB), max attachments per post, allowed extensions/MIME groups, and max avatar upload size in `/admin/settings` (wired cleanly to multipart body limits and upload validation).
  - **Anti-Spam Q&A & Email-Domain Blocklist UI:** Let admins create/edit/delete registration Q&A challenge questions + accepted answers (case-insensitive) and manage blocked/disposable email domains directly in Admin, keeping registration 100% self-contained with zero third-party CAPTCHAs.

### `IDEA-033` — Actionable Admin Overview Dashboard & Tabbed Site Settings
- **Type:** UX / Admin Polish (`P3`)
- **Status:** `Under Review`
- **Problem:** `/admin` currently renders a minimal 6-bullet count list without surfacing pending work items or recent staff/admin actions, and `/admin/settings` is growing into a single long vertical form.
- **Proposed Scope:**
  - Upgrade `/admin` (`admin_dashboard.html`) into an actionable command center with an **"Action Needed"** strip (*Pending User Approvals*, *Open Reports*, *Mod Approval Queue*, *Dead Background Jobs*, *Quarantined WASM Plugins*) linking directly to `/mod/approval`, `/mod/reports`, `/admin/plugins`, and `/admin/maintenance`, plus a **System Health** summary card (version, DB size, storage backend, SMTP, active SSE count) and a **Recent Admin Audit Log** snippet linking to `/mod/audit`.
  - Organize `/admin/settings` into clear, navigable sections/tabs (*General · Posting & Uploads · Presence & Stats · Anti-Spam & Security · Media & Embeds · Federation*) while preserving single-form / no-JS accessibility.

### `IDEA-034` — Streaming Inline Video/Audio Playback, Zero-FFmpeg Poster Thumbnails & Separate Media Upload Policies
- **Type:** Feature / Media & Performance (`P2`)
- **Status:** `Under Review`
- **Problem:**
  - Inline `<video>`/`<audio>` attachment playback currently loads the full file into memory in `composer_handlers.rs` before slicing HTTP `206 Range` responses on `LocalBlobStore`, risking memory spikes on large clips.
  - Uploaded videos render only in the bottom Attachments box (not inline inside post bodies), show no poster preview frame in posts or Thread Gallery (`?gallery=1`), omit `playsinline` for iOS Safari, and do not auto-pause sibling players on the page.
  - Admins cannot independently toggle or set a separate file-size cap for video/audio uploads vs. images.
- **Proposed Scope:**
  - **Streaming Range reads:** Add chunked `get_range` streaming on `BlobStore` / `LocalBlobStore` so HTTP `206 Partial Content` video/audio scrubbing uses constant low memory without buffering whole files in RAM (while retaining `X-Accel-Redirect` and S3/R2 `presign_get` offloading).
  - **Zero-FFmpeg client-captured poster thumbnails:** When uploading a video in the composer, capture an optional raw decoded video frame via browser `<video>` + `<canvas>` (`drawImage` of raw video pixels only—completely theme/dark-mode independent, seeking to `min(1.0s, duration * 0.1)` to avoid black fade-in frames, zero server `ffmpeg` binary required). Treat the poster strictly as untrusted upload input server-side (validate JPEG/WebP/PNG magic bytes, strip EXIF/metadata, enforce a `256 KB` cap), falling back gracefully to a clean themed video card if the browser cannot decode the codec or JS is disabled.
  - **Inline playback polish:** Support placing uploaded video/audio attachments inline inside post bodies, add `playsinline` on `<video>`, expand safe audio types (`audio/flac`, `audio/aac`), and auto-pause other active `<video>`/`<audio>` players on the same page when a user starts playing a new clip.
  - **Privacy & admin controls:** Keep external direct `.mp4`/`.webm`/`.mp3` URLs strictly click-to-load (zero external preloading on page load per `IDEA-025`), and expose separate admin toggles + max size caps for video/audio uploads vs. image attachments in `/admin/features` and `/admin/settings`.

### `IDEA-035` — Built-In SEO & Social-Share Meta (`sitemap.xml`, `robots.txt`, OpenGraph & JSON-LD)
- **Type:** Feature / Discoverability (`P2`)
- **Status:** `Under Review`
- **Problem:** Public Boardwright forums currently lack `/sitemap.xml`, `/robots.txt`, OpenGraph share previews, and Schema.org structured data, limiting search-engine indexing and link-preview quality when topics are shared in chat apps.
- **Proposed Scope:**
  - Serve RBAC-safe `/sitemap.xml` (and chunked sitemap index for large forums) listing **only guest-readable public boards and topics** (strictly empty/404 in Private Forum Mode).
  - Serve dynamic `/robots.txt` (admin-customizable, automatically emitting `Disallow: /` in Private Forum Mode and disallowing `/search`, `/login`, `/mod`, `/admin` on public forums).
  - Emit clean `<link rel="canonical">`, `<meta name="description">`, OpenGraph (`og:title`, `og:description`, `og:type`, `og:url`), and `DiscussionForumPosting` JSON-LD on public topic/board pages (omitted or minimized in Private Forum Mode so private titles never leak).

### `IDEA-036` — Simple Custom Markdown Pages (`/pages/{slug}`) & Admin Navigation Menu Editor
- **Type:** Feature / Admin UX (`P2`)
- **Status:** `Under Review`
- **Problem:** Forum owners routinely need simple static pages (Rules, FAQ, About, Privacy Policy) and custom navigation links (e.g., main website, Wiki, Discord) without editing theme templates or introducing an unsafe PHP/HTML CMS.
- **Proposed Scope:**
  - Add an Admin **Custom Pages** manager (`custom_pages` table) rendering sanitized Markdown (`pulldown-cmark` + `ammonia`, zero arbitrary HTML/JS execution) at `/pages/{slug}` with optional visibility (`public` / `members_only` / `staff_only`) and a one-click option to pin in the header nav or footer.
  - Add an Admin **Navigation Menu Editor** letting owners reorder, hide, or add custom external/internal links to the primary nav bar and footer (stored in `settings` JSONB, cleanly themed across `default` and `retro-bbs`).

### `IDEA-037` — Zero-CDN Built-In Searchable Unicode Emoji Picker
- **Type:** Feature / UX (`P2`)
- **Status:** `Under Review`
- **Problem:** The composer currently provides custom Smiley packs and self-hosted GIFs, but has no built-in Unicode Emoji picker, leaving fresh forums without an out-of-the-box emoji button until an admin uploads custom smiley packs.
- **Proposed Scope:**
  - Bundle a compact, self-hosted Unicode emoji dataset (zero third-party CDNs) with category tabs, keyword search, skin-tone selector, and recent-emoji history (`localStorage`) wired into both Visual and Source composer modes alongside Custom Smileys and Local GIFs.

### `IDEA-038` — PM Conversation Polish (PM Attachments, Starred/Pinned PMs & Lock/Leave Controls)
- **Type:** Feature / Messaging (`P2`)
- **Status:** `Under Review`
- **Problem:** Threaded Private Messages currently lack image/file attachments, starring/pinning important conversations, and clean leave/lock controls for multi-participant threads.
- **Proposed Scope:**
  - Allow uploading images/files in Private Messages using the existing EXIF-stripped `BlobStore` pipeline, enforcing strict **participant-only RBAC** (plus `joined_at_pm_id` visibility fences!) on `/attachments/{id}` so PM attachments can never be accessed by non-participants.
  - Add per-user **Star / Pin** toggles on PM conversations (with a Starred filter tab) plus clean **Leave Conversation** and starter/staff **Lock Conversation** controls.

### `IDEA-039` — Strictly Opt-In Generic OIDC / OAuth2 Login (Self-Hosted & Social Providers)
- **Type:** Auth / Integration (`P2`)
- **Status:** `Under Review`
- **Problem:** Many self-hosters run centralized identity providers (Authentik, Keycloak, Authelia, Pocket ID) and many public communities want optional GitHub/Discord/Google sign-in, while Boardwright currently supports only local passwords and passkeys.
- **Proposed Scope:**
  - Add strictly **opt-in, disabled-by-default** generic OpenID Connect (OIDC) / OAuth2 provider support (multiple configured providers via Admin/config, PKCE + state/nonce CSRF protection, encrypted client secrets via `SecretKeyring`).
  - Preserve [NON_GOALS.md](../NON_GOALS.md) #7: local username/password + TOTP 2FA + passkeys remain 100% first-class and never require external SSO; support linking/unlinking OIDC identities in `/settings/account` and honoring `registration_mode` (`open` / `approval` / `invite_only` / `closed`) and `allowed_login_cidrs` on OIDC sign-in.

---

## Deferred (Post-Beta)

### `DEF-001` — Per-Board Custom SVG Icon Picker (`/admin/boards`)
- **Why deferred:** `BP-013` solves the core readability gap with high-contrast default board/sub-board icons; per-board custom icons from a built-in zero-CDN SVG icon set (chat, wrench, bug, megaphone, book, archive, lightbulb) is nice visual customization for `v1.6+` once the core icon system settles.
- **Revisit trigger:** Community admins ask to differentiate thematic boards visually on the index.

### `DEF-002` — Gamified Trophies, XP Levels & Achievement Trees
- **Why deferred:** Can add clutter and distract from high-signal discussion on serious or technical communities; better suited as an optional WASM/first-party plugin rather than core bloat.
- **Revisit trigger:** Strong demand from multiple beta communities; build as an opt-in plugin rather than core.

### `DEF-003` — Integrated Real-Time Shoutbox / Chatroom
- **Why deferred:** Overlapping surface area with forum threads and high moderation overhead; better implemented as an optional plugin if desired.
- **Revisit trigger:** Explicit operator/community need for ephemeral live chat alongside threads.

---

## Won't Do

> Cross-checked against [NON_GOALS.md](../NON_GOALS.md). Documented here with rationale and revisit criteria so decisions stay transparent.

### `WD-001` — Legacy HTML-Mutating WYSIWYG Editors on Historical BBCode (Superseded for Markdown by `BP-022`)
- **Why rejected for BBCode:** Legacy HTML-mutating WYSIWYG editors (TinyMCE / Froala / SCEditor) routinely corrupt nested BBCode (`[quote]`, `[code]`, `[table]`, custom mod tags) during HTML↔BBCode round-trips, violating [NON_GOALS.md](../NON_GOALS.md) #4.
- **Chosen alternative:** `BP-022` ships a self-hosted, zero-CDN TipTap/ProseMirror visual editor as the default experience for **Markdown** (serializing cleanly to Markdown with a `Visual | Source | Preview` toggle), while keeping **BBCode** edits strictly in lossless `Source | Preview` mode.
- **Revisit trigger:** Only if a future strictly lossless BBCode AST visual editor proves 100% round-trip fidelity on historical BBCode corpuses.

### `WD-002` — Algorithmic "Hot / Trending" Feeds & Infinite Scroll
- **Why rejected:** Conflicts directly with [NON_GOALS.md](../NON_GOALS.md) #5 (honest chronological ordering, numbered pagination, and predictable classic bulletin-board ergonomics).
- **Chosen alternative:** Chronological boards, `/unread`, `/recent`, structured Search, and opt-in `bw-activity` analytics charts.

### `WD-003` — Mandatory External CAPTCHA / Third-Party CDN Asset Loading
- **Why rejected:** Conflicts with [NON_GOALS.md](../NON_GOALS.md) #6–#7 (zero external CDN supply-chain/privacy leakage and self-contained anti-spam via honeypot, submit timing, invite codes, and Q&A).
