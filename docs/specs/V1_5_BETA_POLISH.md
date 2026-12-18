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

## Approved — Batch A (`v1.5.2` — Visual Polish, Profile Posts, Inline Media & Rich Embeds)

### `BP-006` — Flagship Tasteful Colorful Dark Mode (`midnight`), `graphite` Scheme & Zero-Noise Nav Badges
- **Type:** UX / Theme (`P2`)
- **Status:** `Approved (v1.5.2)`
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
- **Status:** `Approved (v1.5.2)`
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
- **Status:** `Approved (v1.5.2)`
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
- **Status:** `Approved (v1.5.2)`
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

## Approved — Batch B (`v1.5.3` — Classic Community Parity Mods)

### `BP-009` — Per-Board 1–5 Star Topic Rating Bar & Search Filter
- **Type:** Feature / Classic Parity (`P2`)
- **Status:** `Approved (v1.5.3)`
- **Specification:**
  - Migration adding `boards.enable_topic_ratings`, `topic_ratings (topic_id, user_id, rating 1..5)`, and denormalized `topics.rating_avg` / `topics.rating_count`.
  - Interactive CSRF-protected `POST /topics/{id}/rate` control on enabled boards, compact star badge on board topic rows, and `rating:>=N` / `min-rating:N` structured Search operator (`bw-core::search` + PG FTS + `/search` UI).

### `BP-010` — Per-User Login IP Allowlist
- **Type:** Security / Classic Parity (`P2`)
- **Status:** `Approved (v1.5.3)`
- **Specification:**
  - Migration adding per-user allowed login IP/CIDR entries (`user_allowed_ips` or `users.allowed_login_cidrs`), editable in `/settings/account` with current-IP display and self-lockout guard.
  - Enforced on password and passkey login against trusted client IP (`client_ip.rs`), audit-logged on rejection, with admin emergency clear in `/admin/users`.

### `BP-011` — Privacy-First Opt-In Composer GIF & Sticker Picker
- **Type:** Feature / UX (`P2`)
- **Status:** `Approved (v1.5.3)`
- **Specification:**
  - Self-hosted GIF/sticker packs managed under `/admin/smileys` (served from `/assets/gifs/{filename}`, zero external calls) plus strictly opt-in admin-configured external search provider (`composer.gif_provider = none|giphy|tenor`, disabled by default) proxied server-side via rate-limited authenticated `GET /api/gifs/search` so member IPs never contact third-party trackers.
  - Picker button stays hidden when both local packs are empty and external provider is `none`.

### `BP-006b` — Classic Familiarity & Secondary Toolbar Decluttering
- **Type:** UX / Theme (`P2`)
- **Status:** `Approved (v1.5.3)`
- **Specification:**
  - Group secondary thread tools (Reader Mode, Threadmarks, Gallery, Slow Mode) into a compact **More Tools** disclosure menu on narrow viewports while keeping Reply, Quote, Unread, and Pagination prominent.

---

## Approved — Batch C (`v1.5.4` — SMF Third-Party Mod Importers & Attachment Resilience)

### `BP-012` — Optional Third-Party SMF Mod Table Importers & Attachment Resilience
- **Type:** Migration (`P2`)
- **Status:** `Approved (v1.5.4)`
- **Specification:**
  - Extend `bw-import` IR and `bw-import-smf` to auto-detect and idempotently import optional third-party SMF tables when present: post reactions (`{prefix}rates_types` + `{prefix}rates` → `plg_reactions_*`), message bookmarks (`{prefix}message_bookmarks` → `plg_bookmarks_items`), topic ratings (`{prefix}topic_ratings` → `topic_ratings`), and optional historical monthly online-peak summaries via a generic CLI flag.
  - Tolerate attachment file-size mismatches (record actual file bytes + SHA-256 and emit summary warning) and missing files on disk (log warning without aborting import).

---

## Ideas / Under Review (Not Committed Yet)

*(None currently — all triaged items have been promoted into Batches A–C above.)*

---

## Deferred (Post-Beta)

*(None yet.)*

---

## Won't Do

*(None yet — cross-check candidates against [NON_GOALS.md](../NON_GOALS.md).)*
