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

## Ideas / Under Review (Not Committed Yet)

### `IDEA-001` — Visual "New Posts" Divider, Unread Post Accent & `:target` Arrival Highlight
- **Type:** Feature / UX (`P2`)
- **Status:** `Under Review`
- **Problem:** `topic_view_get` already computes `is_new` from the viewer's pre-visit read cutoff before advancing `topic_read_state`, but `topic_view.html` only renders a small `New` badge in the desktop post header—with no divider between read and unread posts, no post-card highlight, no `New` badge in `.bw-post-mobile-bar`, and no arrival highlight on `#post-{id}`.
- **Proposed Scope:**
  - Render a horizontal **`New posts since your last visit`** divider rule directly above the first `is_new` post on the page (when older read posts appear above it), with a matching ASCII rule in `retro-bbs` and optional page unread count (*"3 new posts below"*).
  - Add `is-new` to `<article class="bw-post">` for a subtle 3px left accent bar and faint header tint (consistent with `BP-013` unread row bars), and surface the `New` pill inside `.bw-post-mobile-bar`.
  - Add a brief CSS `:target` arrival highlight on `.bw-post:target` when landing via `/topics/{id}/unread`, post permalinks, or **Jump to Solution**.
  - Surface a **Jump to First Unread** toolbar button when opening an earlier page of a topic with unread replies on a later page, plus a subtle *"More unread posts on Page N →"* cue when unread posts continue past the current page.

### `IDEA-002` — "Mark Unread From Here" Post Action
- **Type:** Feature / UX (`P3`)
- **Status:** `Under Review`
- **Problem:** Because viewing a topic page immediately advances `topic_read_state`, readers who skim part of a thread and want to pick back up at a specific post later have no way to roll their read pointer back.
- **Proposed Scope:**
  - Add an explicit post-menu action (**Mark unread from here**) that updates `topic_read_state.last_read_post_id` to the immediately preceding post ID (explicitly bypassing monotonic `GREATEST` only for this deliberate user-initiated action, while clamping against `users.read_cutoff_post_id` / `board_read_state` or explaining when a global/board cutoff is newer).

### `IDEA-003` — Fix Existing SSE Alert Mismatch, Live Nav Badges & Proxy/Visibility Hardening
- **Type:** Confirmed Bug + Hardening (`P2`)
- **Status:** `Under Review`
- **Problem:**
  - `crates/bw-web/src/wave2_handlers.rs` emits SSE event `"alert_update"`, whereas `themes/default/assets/app.js` listens for `"user_alert"`, silently preventing live notification badge updates.
  - `#bw-live-reply-banner` in `topic_view.html` is pinned only at the top of the page (invisible while scrolled down reading or composing) and links to `topic.base_url` (Page 1) rather than `/topics/{id}/unread` or the current page.
  - `GET /events/stream` does not yet emit `X-Accel-Buffering: no` / `Cache-Control: no-cache, no-transform`, does not suppress self-echo (`author_id`), and stays open on hidden background tabs.
- **Proposed Scope:**
  - Align the SSE alert event contract and stream live increments to all three header badges (`#bw-nav-notifs`, `#bw-nav-pms`, `#bw-nav-unread`) plus an optional browser tab title counter (e.g., `(3) Topic Title`).
  - Include `author_id` on `LiveEvent::TopicReply` to suppress self-echo in the posting user's tab, add anti-buffering headers (`X-Accel-Buffering: no`, `Cache-Control: no-cache, no-transform`), and pause/reconnect `EventSource` cleanly on `visibilitychange` (with a lightweight catch-up check on return).
  - Add an admin kill switch (`live_updates.enabled`) for ultra-low-resource hosts.

### `IDEA-004` — Sticky Bottom Live Reply Pill, Pre-Submit Reply Collision Warning & Click-to-Append In Place
- **Type:** Feature / UX (`P2`)
- **Status:** `Under Review`
- **Problem:** On active threads, reloading the whole page loses scroll context and interrupts Quick Reply composition, and users composing a reply aren't warned when someone else has already answered.
- **Proposed Scope:**
  - Show a non-intrusive floating bottom pill (*"2 new replies (latest by Alice) — Load"*) visible while reading or typing.
  - Show a classic SMF-style inline warning above **Post Reply** if new replies arrive while composing in Quick Reply (*"1 new reply was posted while you were typing — Load to review"*).
  - When on the **last page** with capacity remaining (`< posts_per_page`), clicking **Load** fetches a server-rendered HTML fragment (`GET /topics/{id}/posts/after/{last_post_id}`) and appends the new `<article class="bw-post is-new">` cards above Quick Reply with the **"New posts"** divider automatically placed above them—preserving unsaved Quick Reply text and advancing `topic_read_state` cleanly. When replies roll onto `page + 1`, switch the button to *"New replies on Page N+1 →"* to preserve numbered pagination (`NON_GOALS.md` #5).

### `IDEA-005` — Live Board / Unread / Recent Activity Bar, Live PM Threads & Live Reaction/Poll Counts
- **Type:** Feature / UX (`P3`)
- **Status:** `Under Review`
- **Proposed Scope:**
  - Broadcast strictly RBAC-filtered board/topic activity events so `/`, `/boards/{id}`, `/unread`, and `/recent` display a calm *"3 updated topics — Refresh list"* bar (never shifting rows out from under a user's cursor automatically).
  - Stream incoming messages on `/messages/{id}` (click-to-load or optional append) and lightweight live updates for reaction pill counts and poll vote totals on the open topic.

### `IDEA-006` — Opt-In "Live Thread" Auto-Append Mode & User Pause/Resume Controls
- **Type:** Feature / UX (`P2`)
- **Status:** `Under Review`
- **Proposed Scope:**
  - **User preference (`/settings/preferences`):** Add a persistent `Live updates` setting with three modes: **`Off`** (no `EventSource` connection), **`Notify Banners` (default)**, and **`Auto-Load New Replies`** (opt-in live thread mode on the last page).
  - **One-click inline Pause / Resume toggle:** Add a subtle `Live ●` / `Paused ⏸` toggle right on the live toast/toolbar (persisted for the session or locally) so any user can pause live updates immediately while reading, quoting, or taking screenshots—then resume and catch up cleanly without losing events.
  - **Smart automatic pause (no scroll hijacking):** Even when `Auto-Load` is enabled, automatically pause DOM insertion whenever the user is scrolled away from the bottom reading earlier posts, actively editing an inline Quick-Edit form, or on a hidden tab—falling back gracefully to the non-intrusive *"N new replies — Load"* pill.

### `IDEA-007` — Dynamic "Who's Online" & "Users Viewing" Presence Refresh
- **Type:** Feature / UX (`P3`)
- **Status:** `Under Review`
- **Proposed Scope:**
  - **Live `/who` table partial:** Quietly refresh the summary counts and active-users table (`GET /who?partial=1&filter=...`) every 30–45s when the tab is visible, paired with the shared **Pause / Resume (`Live ●` / `Paused ⏸`)** toggle, a manual **Refresh** button, and an *"Updated just now"* timestamp.
  - **Board Index & Scope Viewers:** Softly swap the Board Index **Who's Online** panel and the **"Users viewing this board / topic"** strips (`board_view.html`, `topic_view.html`) on a calm 45–60s cadence (or on tab refocus) without layout shift or noisy per-click SSE churn.
  - **Presence accuracy & privacy guardrails:**
    - Exclude presence partial endpoints from `auth_middleware.rs` `is_trackable_nav` so an idle open `/who` tab does not keep extending the viewer's own `last_seen_at` forever.
    - Preserve strict `hide_online`, `show_guests`, and RBAC `allowed_boards` filtering so restricted board/topic titles and hidden members never leak.
    - Honor the user's global `Live updates: Off` preference, inline Pause toggle, and `visibilityState === "hidden"`.
  - **Note on "is typing…" indicators:** Deliberately avoid chat-style typing indicators by default (they can feel intrusive on classic forums); prefer the calm pre-submit reply collision warning (`IDEA-004`).

### `IDEA-008` — Cross-Tab Read-State & Badge Sync (`BroadcastChannel`)
- **Type:** Feature / UX (`P2`)
- **Status:** `Under Review`
- **Proposed Scope:**
  - Use the browser-native same-origin `BroadcastChannel` API (zero server load, zero dependencies) so reading a topic, marking a board/topic read, or clearing an alert in one tab immediately dims that topic row as read and updates `#bw-nav-unread`, `#bw-nav-notifs`, and `#bw-nav-pms` across all other open tabs.

### `IDEA-009` — Per-Topic Unread Post Count (`+N`) & Quick "Mark Read" on `/unread` Rows
- **Type:** Feature / UX (`P2`)
- **Status:** `Under Review`
- **Proposed Scope:**
  - Display a compact unread post count (e.g., `+3`, capped at `99+`) alongside the `New` / `Jump Unread` badge on `board_view.html` and `unread.html` (batched SQL query, zero N+1) so readers can tell a 1-reply check from a 40-post catch-up at a glance.
  - Add a subtle 1-click cutoff-safe **"Mark read"** action per topic row on `/unread` so users can dismiss threads they want to skip without opening them.

### `IDEA-010` — Header Alerts & PMs Quick-Peek Popover
- **Type:** Feature / UX (`P2`)
- **Status:** `Under Review`
- **Proposed Scope:**
  - Enhance the header **Alerts** (and optionally **PMs**) button with a lightweight HTMX/fetch popover showing the latest 5–8 unread items plus a **"Mark all read"** action—letting members inspect new live alerts without navigating away from the thread or losing scroll/composer state (clean no-JS fallback to `/notifications` and `/messages`).

### `IDEA-011` — Live Open-Thread State Awareness (Topic Locked, Post Edited, Post Soft-Deleted)
- **Type:** Feature / UX (`P2`)
- **Status:** `Under Review`
- **Proposed Scope:**
  - Broadcast topic lock/unlock, post edit, and post soft-delete events on the active topic SSE stream.
  - If a topic is locked while a user is composing in Quick Reply, show an inline notice (*"This topic was just locked"*) while preserving their draft text so work isn't lost on submit.
  - If a currently displayed post is edited or soft-deleted, surface a calm *"Edited just now — refresh post"* chip (or *"This post was removed"* stub) rather than silently mutating text mid-read.

### `IDEA-012` — Live Relative Timestamps (`Just now` → `3m ago`)
- **Type:** UX / Polish (`P3`)
- **Status:** `Under Review`
- **Proposed Scope:**
  - Add lightweight progressive-enhancement JS that refreshes `<time datetime="...">` relative labels every ~60s on visible pages while preserving the exact full timestamp in `title="..."`, keeping freshly appended replies and existing posts visually consistent.

### `IDEA-013` — SSE Sleep/Wake & Connection-Drop Reconnect Catch-Up
- **Type:** Reliability / UX (`P2`)
- **Status:** `Under Review`
- **Proposed Scope:**
  - Detect genuine SSE disconnects (laptop sleep, Wi-Fi blips) cleanly—suppressing noisy flicker on normal tab switches, showing a subtle *"Reconnecting…"* status only during sustained drops, and executing one lightweight catch-up sync for missed replies and header badge counts upon reconnect.

### `IDEA-014` — Live Staff Moderation Queue Badge
- **Type:** Feature / Moderation (`P3`)
- **Status:** `Under Review`
- **Proposed Scope:**
  - Surface a live-updating badge on the **Mod** nav link for staff/moderators whenever a new post report is submitted or a probation post enters `/mod/approval`, gated strictly by staff RBAC.

### `IDEA-015` — Strictly Opt-In Browser Desktop Notifications (PMs, `@mentions`, Quotes)
- **Type:** Feature / UX (`P3`)
- **Status:** `Under Review`
- **Proposed Scope:**
  - Add an explicitly opt-in toggle inside `/settings/preferences` (strictly **off** by default, **never** prompting for browser notification permission on page load per `NON_GOALS.md` #8) using the native browser Notifications API while a tab is open in the background for high-signal personal events only (PMs, `@mentions`, quotes)—zero external push servers.

### `IDEA-016` — Composable "Feature Packs" + Searchable "Individual Features" Admin Manager (`/admin/features`)
- **Type:** Architecture / Admin UX (`P2`)
- **Status:** `Under Review`
- **Problem:** As Boardwright's feature set grows to serve diverse self-hosted communities, a single flat settings page becomes overwhelming—yet rigid one-shot "templates" don't let owners combine capabilities cleanly or inspect what changed.
- **Proposed Scope:**
  - **VS-Installer-inspired two-tab + summary layout (`/admin/features`, also offered during initial setup):**
    - **Tab 1 — Feature Packs (composable capability cards):** Checkbox cards admins can mix and match cleanly (e.g., *Live & Dynamic Experience*, *Rich Media & Visual Authoring*, *Community Engagement*, *Long-Form & Q&A Knowledge Base*, *Private & High-Security Community*, *Federation & External Integrations*). Checking a pack enables its curated bundle of default features while exposing optional sub-features cleanly in the summary pane.
    - **Tab 2 — Individual Features (searchable catalog):** Instant filter/search input (`Search features...`) over coarse-grained grouped toggles (*Live & Presence*, *Composer & Media*, *Community & Social*, *Knowledge & Navigation*, *Security & Privacy*, *Integrations*), showing whether each feature is included via a pack or toggled individually.
    - **Right Sidebar — Active Configuration Summary:** Collapsible tree showing **Core Forum** (always on), each active **Feature Pack** (with expandable included/optional items), **Individual Overrides**, and a clear **impact/conflict callout** before saving (e.g., noting outbound network fetches or flagging that *ActivityPub Federation* is blocked while *Private Forum Mode* is enabled).
  - **Non-destructive toggles & clean 3-tier precedence:**
    - Backed by the existing `settings` JSONB store + first-party plugin switches (`bw-embeds`, `bw-bookmarks`, `bw-activity`, `bw-reactions`). Disabling a feature hides its UI and gates its routes cleanly **without deleting existing database data**.
    - Enforce **Admin Feature Policy → Board Override (where applicable) → User Preference** (automatically hiding user preferences for disabled features).
    - Keep baseline UX polish (such as the *"New posts"* divider, `:target` highlight, and cross-tab sync) always on as part of **Core Forum** so the catalog stays focused and avoids 200-checkbox sprawl.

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
