# 01 — Product, UX & URL Specification

This specification defines Boardwright's user-facing pages, URL routing, subpath deployment, legacy SMF URL redirects, theme/HTMX contract, and Wave 1–3 feature scope.

---

## 1. UX Principles & Information Density

1. **Classic Bulletin-Board Ergonomics:**
   - High information density: scannable tabular/row layouts showing board hierarchy, topic status icons, page links, reply/view counts, and last-post attribution at a glance.
   - True numbered pagination (`1, 2, 3 … N`), never infinite scroll.
   - Clear breadcrumb trails and jump-to-first-unread links on every topic list and unread view.
2. **Server-Rendered First, Progressive HTMX:**
   - Every core read, compose, reply, search, moderation, and admin action works with plain HTML `<form>` / `<a>` navigation when JavaScript is disabled or unavailable.
   - HTMX (`hx-get`, `hx-post`, `hx-target`, `hx-swap`) enhances high-frequency interactions (live preview, quick reply, mark-read, polling/bookmarks, pagination fragments, inline moderation, notification popover) without duplicating state in a client-side SPA.
3. **Responsive Breakpoints:**
   - **Desktop (`>= 1024px`):** Full multi-column tables, `170px` left-column post author pane, inline horizontal navigation, visible sub-board links.
   - **Tablet (`768px – 1023px`):** Condensed metadata columns (merge reply/view into a compact stack), keep left-column author pane (`150px`), wrap action bars cleanly.
   - **Mobile (`< 768px`):** Card/row layout replacing wide tables, collapsible top navigation drawer, post author pane collapsed into a single compact top header bar (`avatar + username + badge + timestamp + #post`), full-width readable prose, `44px` minimum tap targets on primary actions.
4. **Accessibility Baseline:**
   - Semantic HTML5 landmarks (`<header>`, `<nav>`, `<main>`, `<article>`, `<footer>`).
   - Full keyboard navigation with visible `:focus-visible` outlines.
   - WCAG 2.1 AA contrast ratios in both Light and Dark default theme palettes.
   - Explicit `aria-label` attributes on all icon-only controls (lock/sticky badges, quote button, unread dot, theme toggle, notification bell).

---

## 2. URL Architecture, Subpath Deployment & Legacy Redirects

### 2.1 Subpath Deployment (`site.base_path` & `site.legacy_base_paths`)

Boardwright must run identically at root (`/`) or under a configured subpath (e.g., `/forum`).

- **Configuration:**
  - `site.base_path`: Normalized at startup by stripping any trailing `/` and ensuring a leading `/` when non-empty (e.g., `"/"` → `""`, `"/forum/"` → `"/forum"`).
  - `site.legacy_base_paths`: Optional list of historical base paths (e.g., `["/forum"]`) when a community moves from a subpath to root or another path.
- **Routing & URL Generation Rules:**
  - Axum mounts the main application router under `base_path` (or root when `base_path == ""`).
  - `/healthz` and `/readyz` are mounted under `base_path` **and** (when `base_path != ""`) optionally exposed at root if configured for container orchestrator probes.
  - All templates and redirects **must** build URLs exclusively through MiniJinja helpers `url_for(path)` and `asset_url(path)` (and a Rust `AppUrl` helper) that prepend `base_path`. Hardcoded root-relative `/topics/...` strings in templates are prohibited.
  - Session and CSRF cookies set `Path = {base_path}/` (or `/` if `base_path == ""`) so multiple apps on the same hostname do not collide.
  - Legacy redirect handlers match `{base_path}/index.php`, `{base_path}/`, and any `{legacy_base_path}/index.php` or `{legacy_base_path}/` when query parameters match SMF legacy patterns.

### 2.2 Slug Generation & Authoritative ID Resolution

- **Slug Rules:**
  - Lowercase ASCII transliteration (diacritics folded), replace non-`[a-z0-9]` runs with `-`, trim leading/trailing `-`, truncate cleanly at word/char boundary to max `80` characters.
  - If transliteration produces an empty string (e.g., emoji-only or non-Latin title without ASCII fallback), omit the slug segment and use `/topics/{id}` or `/boards/{id}` directly.
- **Authoritative ID Resolution:**
  - Routes `/boards/{id_and_slug}`, `/topics/{id_and_slug}`, and `/users/{id_and_slug}` parse the leading integer ID before the first `-` (e.g., `1234-hello-world` → `id = 1234`, `1234` → `id = 1234`).
  - For `GET` / `HEAD` requests:
    - If the record exists and the viewer is authorized to see it, compare the supplied slug against the current canonical slug.
    - If the slug is missing (when canonical slug is non-empty) or stale (e.g., title was edited), respond with **`301 Moved Permanently`** to the canonical `{base_path}/{resource}/{id}-{canonical_slug}` preserving query parameters (such as `?page=2`).
    - If the viewer is unauthorized or the record does not exist, enforce auth/404 **before** performing any slug redirect so private titles are never leaked.

### 2.3 Canonical Route Inventory

All paths below are relative to `site.base_path`:

| Method | Path | Purpose | Access / Auth | Wave |
|---|---|---|---|---|
| `GET` | `/` | Board index (categories, boards, Info Center) | Public or Guest-gated | W1 |
| `GET` | `/boards/{id_and_slug}` | Board view (sub-boards + topic list) | Board `board.view` | W1 |
| `GET` | `/topics/{id_and_slug}` | Topic view (posts, poll, quick reply) | Board `board.view` | W1 |
| `GET` | `/topics/{id}/unread` | Jump directly to viewer's first unread post in topic | Authenticated + `board.view` | W2 |
| `GET` | `/posts/{id}` | Permalink resolving to exact topic page + `#post-{id}` | `board.view` + visible post | W1 |
| `GET` | `/search` | Full-text search form and permission-filtered results | `search.use` | W1 |
| `GET` | `/members` | Member directory (searchable, sortable) | `members.view_list` | W1 |
| `GET` | `/users/{id_and_slug}` | User profile (`Overview`, `Posts`, `Topics`, plugin tabs) | `profiles.view` | W1 |
| `GET` | `/attachments/{id}` / `/attachments/{id}/{filename}` | Attachment download / inline image serving | Board `attachment.download` | W1 |
| `GET` | `/avatars/{id}` | User avatar image serving | Public or Guest-gated | W1 |
| `GET`/`POST` | `/boards/{id}/new-topic` | Create new topic (+ optional initial poll/attachments) | `topic.create` | W2 |
| `GET`/`POST` | `/topics/{id}/reply` | Full-page or quick reply composer | `post.reply` (respecting lock) | W2 |
| `GET`/`POST` | `/posts/{id}/edit` | Edit existing post (+ optional edit reason) | `post.edit_own` / `post.edit_any` | W2 |
| `GET` | `/posts/{id}/revisions` | View post edit revision history & diffs | `post.view_revisions` / Mod | W2 |
| `POST` | `/composer/preview` | HTMX server-rendered preview (Markdown or BBCode) | Authenticated | W2 |
| `GET`/`POST`/`DELETE` | `/composer/drafts` | List, autosave, or discard `user_drafts` | Authenticated | W2 |
| `POST` | `/composer/attachments` | Async attachment upload returning draft attachment ID/card | Authenticated + `attachment.upload` | W2 |
| `GET` | `/unread` | Topics with unread posts across accessible boards | Authenticated | W2 |
| `GET` | `/unread/replies` | Participated/watched topics with unread replies | Authenticated | W2 |
| `GET` | `/recent` | Chronological Recent Posts feed across accessible boards | Public or Guest-gated | W1 |
| `GET` | `/feed`, `/boards/{id}/feed`, `/topics/{id}/feed` | RSS/Atom feeds (public or `?token={feed_token}` in private mode) | `board.view` / Feed Token | W2 |
| `GET` | `/watched` | Watched topics & subscribed boards management | Authenticated | W2 |
| `POST` | `/mark-read` | Cutoff-safe Mark All / Board / Topics Read | Authenticated | W2 |
| `GET` | `/messages` | PM conversations inbox (folders & labels) | Authenticated + `pm.use` | W2 |
| `GET`/`POST` | `/messages/new` | Start a new PM conversation | Authenticated + `pm.use` | W2 |
| `GET`/`POST` | `/messages/{id}` | View PM conversation thread & reply / manage labels | PM participant | W2 |
| `GET`/`POST` | `/notifications` | Notification list, popover feed, and mark-read | Authenticated | W2 |
| `POST` | `/polls/{id}/vote` | Cast or change vote in a poll | `poll.vote` + `board.view` | W2 |
| `GET`/`POST` | `/settings/account` | Email, password, TOTP 2FA setup & recovery codes | Authenticated | W2 |
| `GET`/`POST` | `/settings/profile` | Display name, avatar, signature, custom profile fields | Authenticated | W2 |
| `GET`/`POST` | `/settings/preferences` | Theme (Light/Dark/Auto), timezone, composer format, notifications, ignored users | Authenticated | W2 |
| `GET`/`POST` | `/settings/sessions` | Active sessions list & revoke session / revoke all | Authenticated | W2 |
| `GET`/`POST` | `/login`, `/logout`, `/2fa` | Sign in, sign out, TOTP / recovery-code challenge | Public | W2 |
| `GET`/`POST` | `/register`, `/verify-email`, `/password-reset` | Registration (per configured mode), email verification, password reset | Public | W2 |
| `GET` | `/mod` | Moderation dashboard summary | Staff (`is_staff` / mod) | W2 |
| `GET`/`POST` | `/mod/approval` | Unapproved topics & posts queue + registration approvals | Mod perm | W2 |
| `GET`/`POST` | `/mod/reports` | User reports queue (posts & PMs) with resolution notes | `mod.reports` | W2 |
| `GET`/`POST` | `/mod/warnings` | Issue & inspect user warnings | `mod.warn` | W2 |
| `GET`/`POST` | `/mod/bans` | Manage user, email-pattern, and IP-CIDR bans | `mod.ban` | W2 |
| `GET` | `/mod/audit` | Searchable immutable moderation audit log | Staff (`mod.audit_view`) | W2 |
| `POST` | `/mod/topics/{id}/{action}` | Lock, sticky, move, split, merge, soft-delete, restore, purge | Topic/Board mod perm | W2 |
| `POST` | `/mod/topics/{id}/reply-bans` | Add/remove thread-level reply ban for a user | `mod.reply_ban` | W2 |
| `POST` | `/mod/posts/{id}/{action}` | Soft-delete, restore, approve, purge | Post/Board mod perm | W2 |
| `GET`/`POST` | `/admin` & `/admin/*` | Admin dashboard, settings, boards, groups, permissions, users, invites, fields, smileys, themes, plugins, webhooks, maintenance | Admin (`is_admin`) | W2/W3 |
| `GET` | `/plugins/{plugin_id}/*` | Routes registered by compile-time plugins | Plugin-defined | W1–W3 |
| `GET` | `/themes/{theme_id}/assets/*` | Static assets (CSS/JS/fonts/icons) for installed themes | Public (path-traversal sandboxed) | W1 |
| `GET` | `/assets/*` | Fingerprinted/static core CSS, JS, fonts, smiley assets | Public | W1 |
| `GET` | `/healthz`, `/readyz` | Liveness and PostgreSQL readiness probes | Public (no auth data) | W1 |

### 2.4 Pagination Contract

- **Query parameter:** `?page={N}` (`1`-indexed positive integer).
- **Site-wide defaults (configurable in Admin Settings):**
  - `topics_per_page`: `25`
  - `posts_per_page`: `20`
  - `search_per_page`: `25`
  - `pms_per_page`: `25`
  - `members_per_page`: `50`
- **Canonicalization & Edge Cases:**
  - `?page=1` omits `page=1` in generated canonical links (while accepting `?page=1` cleanly without redirect loops, or setting `<link rel="canonical">` without `?page=1`).
  - `?page=last` resolves directly to `max_page` (`302`).
  - If `N > max_page` (for `max_page >= 1`), redirect (`302`) to `?page={max_page}` (or clamp cleanly) so links to deleted trailing pages recover gracefully.
  - Non-integer or `N < 1` returns `400` or redirects to page `1`.
- **Pager UI:**
  - Classic compact window: `« Prev`, `1`, `…`, `N-2`, `N-1`, **[N]**, `N+1`, `N+2`, `…`, `Max`, `Next »`, plus a compact "Go to page" numeric input for large threads.
  - Include `<link rel="prev">` and `<link rel="next">` in `<head>`.
- **Post Permalink Resolution (`/posts/{id}`):**
  - Computes the 1-based position of `post.id` among **visible** posts in `topic_id` ordered by `(created_at ASC, id ASC)` (excluding soft-deleted/unapproved posts unless the current viewer has permission to see them).
  - Redirects (`302`) to `/topics/{topic_id}-{slug}?page={ceil(position / posts_per_page)}#post-{id}` (omitting `?page=1` when `page == 1`).

### 2.5 Legacy SMF URL Compatibility Table

Middleware inspects requests matching `{base_path}/index.php`, `{base_path}/`, or any configured `{legacy_base_path}/index.php` or `{legacy_base_path}/` when SMF query parameters are present. Both `;` and `&` query parameter separators (classic SMF URL style) must be parsed.

| Legacy SMF Pattern | Target Boardwright Route | Status | Notes |
|---|---|---|---|
| `?topic={id}.msg{post_id}` | `/posts/{post_id}` | `301` | Resolves exact post page + `#post-{post_id}`; falls back to `/topics/{id}` if `post_id` missing |
| `?topic={id}.new` | `/topics/{id}/unread` | `302` | Jumps to first unread post for logged-in user (or page 1) |
| `?topic={id}.{offset}` | `/topics/{id}-{slug}?page={floor(offset / posts_per_page) + 1}` | `301` | Preserves imported page position using site `posts_per_page` |
| `?topic={id}` | `/topics/{id}-{slug}` | `301` | Canonical topic page 1 |
| `?board={id}.{offset}` | `/boards/{id}-{slug}?page={floor(offset / topics_per_page) + 1}` | `301` | Preserves imported board page position |
| `?board={id}` | `/boards/{id}-{slug}` | `301` | Canonical board page 1 |
| `?action=dlattach;topic={t};attach={a}` | `/attachments/{a}` | `301` | Enforces board attachment permissions at target |
| `?action=profile;u={id}` | `/users/{id}-{slug}` | `301` | If `u` omitted, redirects to current user's profile or `/login` |
| `?action=unread` | `/unread` | `302` | — |
| `?action=unreadreplies` | `/unread/replies` | `302` | — |
| `?action=search` / `?action=search2` | `/search` | `302` | Preserves `search` query term as `?q=...` when present |
| `?action=pm` | `/messages` | `302` | — |
| `?action=login` / `?action=register` | `/login` / `/register` | `302` | — |

> **Private-Forum Security Rule:** When `allow_guest_access = false` and the caller is unauthenticated, legacy redirect resolution **must not** query or reveal canonical slugs or verify whether a `topic_id`/`board_id`/`post_id` exists. Instead, redirect directly to `/login?next={percent_encoded_original_relative_url}` (`302`), and resolve the legacy redirect only after the user signs in.

---

## 3. Global Layout, Navigation & Private-Forum Chrome

### 3.1 Top Header & Navigation Bar
- **Left:** Site logo / forum title linking to `{base_path}/`.
- **Primary Nav Links:**
  - `Boards` (`/`)
  - `Unread` (`/unread`) with live unread topic count badge (authenticated only)
  - `Search` (`/search`)
  - `Members` (`/members`)
  - `Mod` (`/mod`) with combined open reports + approval queue badge (staff only)
  - `Admin` (`/admin`) (admins only)
- **Right Utility Cluster:**
  - Quick Search input (desktop)
  - Theme switcher button (`Light` / `Dark` / `Auto`)
  - Messages link (`/messages`) with unread PM count badge (authenticated + `pm.use`)
  - Notifications bell (`/notifications`) with HTMX popover + unread count badge (authenticated)
  - Account menu: Avatar + Display Name → `Profile`, `Watched`, `Drafts`, `Settings`, `Logout` (or `Sign In` / `Register` when unauthenticated)
- **Sub-bar / Breadcrumb Trail:**
  - `Forum Name › Category › Parent Board › Current Board › Topic Title`
- **Flash / Status Banner Area:**
  - Dismissible server-rendered or HTMX OOB alerts (`success`, `info`, `warning`, `error`).

### 3.2 Private-Forum Guest Experience (`allow_guest_access = false`)
When `allow_guest_access = false`:
- Unauthenticated visitors can access **only**:
  - `/login`, `/2fa`, `/register` (only if registration mode is not `closed`), `/verify-email`, `/password-reset`
  - `/assets/*` (CSS/JS/logo needed to render login screen)
  - `/healthz` and `/readyz` (returning minimal JSON `{"status":"ok"}` with zero community metadata)
- Every other route returns `302` to `/login?next={safe_relative_url}` for HTML navigation, or `401 Unauthorized` for non-navigation API/HTMX/attachment requests.
- **Zero Information Leakage:** Login screen renders **only** the forum title/brand, optional customizable welcome notice, and auth form—no board names, topic counts, user counts, online users, avatars, or custom theme metadata tied to user records.

---

## 4. Page-by-Page Functional Specification

### 4.1 Board Index (`/`)
- **Wave:** W1 (view) / W2 (mark-read, unread indicators) / W3 (`bw-activity`).
- **Structure:**
  - Collapsible **Categories** (user collapse state persisted in cookie/user preference).
  - **Board Rows** inside each category:
    - Read/Unread board status icon (with link to board unread or mark-board-read).
    - Board title + description + compact **Sub-boards** inline pill list (showing unread dots on sub-boards with unread posts).
    - Moderator list (optional, configurable).
    - **Topics / Posts** counts (clean tabular numbers).
    - **Last Post** column: Topic title (truncated with tooltip), link to last post (`/posts/{last_post_id}`), author link, relative timestamp (with exact UTC/local `<time title="...">` tooltip).
    - Redirect boards (`redirect_url != NULL`) display redirect icon and external/target link behavior without topic/post counters.
  - **Action Bar:** `Mark All Read` (POST `/mark-read` carrying highest visible `last_post_id` cutoff).
  - **`board_index_panel` Plugin Slot:** Renders plugin panels such as `bw-activity`.
  - **Info Center (Bottom Box):**
    - Total members, topics, posts, newest member (hidden from guests when `allow_guest_access = false` or `hide_stats_from_guests = true`).
    - Who's Online (active within last 15 minutes; honors user "Hide online status" preference, showing invisible users only to staff with an indicator).

### 4.2 Board View (`/boards/{id}-{slug}`)
- **Wave:** W1 (view) / W2 (posting, quick-mod, unread).
- **Header:** Board title, description, `Watch Board` / notification toggle, `New Topic` CTA button (if `topic.create`), `Mark Board Read` button (carrying highest visible `post_id` as `cutoff_post_id`).
- **Sub-boards Section:** Shown above topic list if the board has child boards the viewer can access.
- **Topic List Controls:**
  - Sort dropdown: `Last Post (Desc)` (default), `Created (Desc)`, `Most Replies`, `Most Views`, `Title (A–Z)`.
  - Filter tabs: `All`, `Unread` (auth), `My Topics` (auth), `Unanswered`, `Polls`, plus **Topic Prefix** filter dropdown (when the board has prefixes configured) and optional `Show Hidden/Ignored Topics` toggle.
  - Top & bottom numbered pagination.
- **Topic Table Columns:**
  - **Status Icon:** Unread/read state, Sticky pin, Locked padlock, Poll icon, Unapproved highlight (for mods), Soft-deleted tint (for mods).
  - **Topic Title & Metadata:**
    - `New` unread badge linking directly to `/topics/{id}/unread`.
    - Styled **Topic Prefix** pill (when assigned, e.g., `[News]`, `[Solved]`), clicking filters the board by that prefix.
    - Topic title linking to `/topics/{id}-{slug}`.
    - Inline quick-page links (`1 2 3 … 14`) for multi-page topics.
    - Starter author & creation date.
  - **Topic Ignoring:** Topics marked `Ignore / Mute` (`is_unwatched = true` / `is_hidden = true`) are excluded from `/unread` and optionally hidden/dimmed on board lists with a subtle toggle to unhide.
  - **Replies / Views:** Compact integer counts.
  - **Last Post:** Author, relative timestamp, direct arrow link to `/posts/{last_post_id}`.
  - **Quick-Mod Checkboxes (Moderators Only):** Select multiple topics → Sticky/Unsticky, Lock/Unlock, Move, Merge, Soft-Delete, Restore, or **Mark Selected Read** (carrying visible `last_post_id` cutoff).

### 4.3 Topic & Post View (`/topics/{id}-{slug}`)
- **Wave:** W1 (view, lightbox, poll display) / W2 (reply, quote, multi-quote, voting, revisions, mod tools).
- **Topic Header:**
  - Title, status badges (`Sticky`, `Locked`, `Unapproved`, `Soft-Deleted`), board breadcrumb.
  - Action cluster: `Reply` (jumps to Quick Reply or opens full composer), `Watch / Mute` topic notification dropdown (`Normal`, `Notify on Reply`, `Ignore/Unwatch`), `Print / Compact View` (optional clean print view), and `Mod Tools` dropdown (Sticky, Lock, Move, Split, Merge, Soft-Delete, Restore, Approve, Purge, `Manage Topic Reply Bans`).
  - **Thread-Level Reply Ban Notice:** If the current viewer has an active entry in `topic_reply_bans` for this topic, they can still read the topic normally, while the Quick-Reply box is replaced by a clear banner showing the reason and expiration (if timed).
- **Poll Card (if `topic.poll_id` present):**
  - Question, expiration status, choice bars + vote counts + percentages.
  - Interactive radio/checkbox voting form (`POST /polls/{id}/vote`), change-vote option (if allowed), and results visibility toggle (per poll's `hide_results_until_voted` / `guest_vote` flags).
- **Post Stream (Default: 20 posts/page):**
  - Each post renders as `<article id="post-{id}" class="bw-post">`:
    - **Desktop Left Author Pane (`~170px`):**
      - Display name (link to profile) + primary group badge + staff/admin indicator + custom user title.
      - Avatar (`96x96` max display size).
      - Post count, join date (`Member since YYYY`), online indicator dot (if visible).
    - **Mobile Author Bar (`< 768px`):**
      - Single horizontal compact header: `36px` avatar, display name, primary badge, post `#N` permalink, relative timestamp.
    - **Post Main Column:**
      - **Post Header:** Post `#1` / `#2` ordinal + `/posts/{id}` permalink copy link, timestamp (`<time>`), `New` badge (if unread for viewer), post subject (shown when distinct from `Re: {Topic Title}`), IP address link (visible to moderators/admins only).
      - **Post Body:** Rendered sanitized HTML (`posts.body_html_cache`), styled typography, code blocks with language label + Copy button, collapsible `[spoiler]`, responsive tables (`overflow-x: auto`), `bw-embeds` rich cards.
      - **Attachments Section:**
        - Non-inline image attachments rendered as thumbnail grid opening a **keyboard-accessible Lightbox** (prev/next image across the post/page, filename, dimensions, download link).
        - Non-image attachments (`.pdf`, `.zip`, logs, etc.) rendered as clean file cards with filename, MIME badge, human file size, and download count.
        - Inline `[attach=ID]` tags render directly at their inline position and are omitted from the bottom attachment box (unless orphan/fallback).
      - **Edit Footer:** Shown if edited after the silent-edit grace window: `Last edited by {editor} {relative_time}` (+ reason if given) + `History ({count})` link to `/posts/{id}/revisions` (when viewer has permission).
      - **Author Signature:** Rendered below a subtle divider (honoring viewer's "Hide signatures" preference).
      - **Post Action Bar:**
        - `Quote` (inserts directly into Quick Reply or opens composer), `Multi-Quote` toggle (`+ Quote` / `Quoted ✓`), `Edit` (author/mod), `Delete` (author/mod), `Report` (authenticated), `Split from here` (mod), plus **`post_action_bar` plugin slot** (e.g., `bw-bookmarks` Bookmark toggle; post-v1.0 `bw-reactions`).
  - **Ignored User Post & Quote Collapse:**
    - Posts authored by users in the viewer's `user_ignores` list collapse into a compact 1-line stub (`Post by ignored user — Click to reveal`).
    - Rendered quote blocks emit `data-quote-author` / `data-quote-author-id` attributes so quotes attributing an ignored user can also collapse cleanly when enabled in `user_ignores.collapse_quotes`.
  - **Soft-Deleted Post Stub (Moderators Only):**
    - Normal users never see soft-deleted posts (and pagination excludes them).
    - Moderators see a compact collapsed notice: `[Deleted by {mod} {time}: {reason}] — Expand Content | Restore | Hard Purge`.
- **Bottom Quick-Reply Form:**
  - Visible when topic is unlocked (or viewer has `mod.reply_locked`) and viewer has `post.reply`.
  - Compact editor with format indicator (`Markdown` / `BBCode`), `Preview`, `Save Draft`, `Attachments`, and `Expand to Full Composer` link (carrying draft/quotes).

### 4.4 Composer & Authoring (`/boards/{id}/new-topic`, `/topics/{id}/reply`, `/posts/{id}/edit`)
- **Wave:** W2.
- **Format Handling:**
  - **New Topic / Reply:** Defaults to site `default_post_format` (`markdown`) or user's preferred format; displays a clean format selector (`Markdown` | `BBCode`) when site policy enables user choice.
  - **Editing Existing Post:** Retains the post's existing `body_format` (`smf_bbcode` posts stay `smf_bbcode`; `markdown` posts stay `markdown`) so historical BBCode is never silently corrupted.
- **Editor Features:**
  - Formatting toolbar tailored to the active format (Bold, Italic, Strike, Link, Quote, Code Block, Image/Attach, Spoiler, List, Smiley picker).
  - `@mention` autocomplete popup querying accessible/active users.
  - **Multi-Quote Tray:** Stored in `localStorage` across pages/topics (`[ {post_id, author, snippet} ]`); clicking "Insert Quotes" formats attributed quotes:
    - In `markdown` mode: `> **@Author** ([post #123](/posts/123)):\n> quoted lines...` (or canonical `[quote author=... link=/posts/123 date=...]` block supported in both modes).
    - In `smf_bbcode` mode: `[quote author=Author link=msg=123 date=1700000000]...[/quote]`.
  - **Live Preview:** `POST /composer/preview` via HTMX renders through the exact server-side pipeline (`pulldown-cmark` or `bw-bbcode` + `ammonia` + `bw-embeds`) so preview matches final output 1:1.
  - **Autosave Drafts (`user_drafts`):** Debounced background save every ~15 seconds + explicit `Save Draft` button; drafts restore automatically with a "Discard Draft" option when reopening the topic or board.
  - **Topic Prefix Selector (New Topic / OP Edit):** Shown when the board has curated prefixes configured (`require_prefix` enforces selection before submit).
  - **Attachments & Clipboard Image Paste:** Drag-and-drop, file picker, or **pasting an image directly from the clipboard** (`paste` event intercepting image blobs) uploads to `/composer/attachments`, validates size/MIME immediately, generates thumbnails, and inserts inline `[attach=ID]` / Markdown image syntax automatically (with one-click `Insert inline` or `Remove`).
  - **Optional Poll Accordion (New Topic / Topic OP Edit):** Question, dynamic choice rows, max votes per user, expiration days/date, allow vote changes, hide results until voted, allow guest votes (if public).
  - **Edit Reason & Revision Grace Window:** Editing within `edit_grace_seconds` (default `180s`) still records a `post_revisions` snapshot for auditability if changed meaningfully, or updates silently without displaying the public "Last edited" footer.

### 4.5 Unread, Recent & Watched Views (`/unread`, `/unread/replies`, `/recent`, `/watched`)
- **Wave:** W1 (`/recent`) / W2 (`/unread`, `/unread/replies`, `/watched`).
- **`/unread`:** Lists all topics across boards the viewer can access that contain posts newer than the viewer's cutoff (`topic_read_state` and `board_read_state.mark_read_cutoff_post_id`), excluding unwatched topics (`is_unwatched = true`).
  - Every topic title links to `/topics/{id}/unread`.
  - Top bar includes `Mark All Read` carrying the maximum visible `last_post_id` as `cutoff_post_id` so newly arriving posts during browsing are never swallowed.
- **`/unread/replies`:** Subset of unread topics where the user previously posted or explicitly subscribed/watched.
- **`/recent`:** Chronological Recent Posts feed across all boards the viewer can access (`board.view`), showing topic/board breadcrumb, author, timestamp, rendered snippet, and direct `/posts/{id}` link (filtering out ignored users' content and soft-deleted/unapproved posts).
- **`/watched`:** Manage subscribed boards and watched/unwatched topics (`Notify` vs `Normal` vs `Unwatched`).

### 4.6 Search (`/search`)
- **Wave:** W1 (basic keyword/board/author FTS) / W2 (private-forum/permission parity, group-by-topic, date/sort filters).
- **Controls:**
  - Search query input parsed safely via PostgreSQL `websearch_to_tsquery` (supports `"exact phrases"`, `-exclude`, `OR` without syntax errors).
  - Filters: Boards multi-select (with "Include sub-boards"), Author username(s), Date range (`Last 24h`, `7d`, `30d`, `1y`, custom range), Search in (`Subject & Body` | `Subject Only`), Display as (`Individual Posts` | `Group by Topic`), Sort (`Relevance` | `Newest First` | `Oldest First`).
- **Results:**
  - Strictly filtered in SQL against boards the current user has `board.view` for, excluding soft-deleted and unapproved posts (unless mod).
  - Displays topic title, board breadcrumb, author, date, and highlighted `ts_headline` snippet linking directly to `/posts/{id}`.

### 4.7 Member Directory, Profiles & User Settings
- **Member Directory (`/members`):**
  - Search by username/display name, filter by primary/display group, sort by `Posts`, `Joined`, `Last Active`, `Name`.
  - Hidden when `members.view_list` is denied (or guest in private-forum mode).
- **User Profile (`/users/{id}-{slug}`):**
  - **Header Card:** Avatar, Display Name, `@username`, primary + secondary group badges, custom title, online status (if visible), `Send PM` button (if `pm.use` and user accepts PMs), `Ignore User` button, `Mod Tools` link (Warn / Ban / Edit User).
  - **Stats Bar:** Post count, Topics started, Joined date, Last active date.
  - **Tabs:**
    - `Overview`: Custom profile fields (grouped cleanly: Contact, Bio, Location, Custom Fields — compatible with imported SMF `custom_fields`), rendered signature.
    - `Posts`: Paginated list of user's visible posts across permitted boards.
    - `Topics`: Paginated list of topics started by user across permitted boards.
    - `profile_tabs` Plugin Slot: e.g., `Bookmarks` (for profile owner), post-v1.0 `Reactions`.
- **User Settings (`/settings/*`):**
  - `Account`: Change email (with verification), change password (requires current password; triggers Argon2id), enable/disable TOTP 2FA + regenerate 10 single-use recovery codes, and manage revocable **Private RSS/Atom Feed Token** (generate / rotate / revoke for `/feed`, `/boards/{id}/feed`, `/topics/{id}/feed`).
  - `Profile`: Display name (if permitted), avatar upload/URL/remove, custom title (if permitted), signature editor (with live preview & length/line limits), custom profile fields.
  - `Preferences`: **Theme** selector (from enabled installed themes when `theme.allow_user_selection = true`) + **Color Scheme** selector (dynamically populated from the chosen theme's declared `color_schemes`), timezone, date format, default composer format, hide signatures/avatars, hide online status, notification delivery preferences (in-app vs email/digest), ignored users list.
  - `Sessions`: Active sessions (browser/OS summary, IP, last active, current badge) with individual revoke and "Log out all other sessions".

### 4.8 Private Messages (`/messages`)
- **Wave:** W2.
- **Model:** Threaded conversations (`pm_conversations`, `pm_participants`, `pm_messages`).
- **Layout:**
  - Left sidebar: `Inbox`, `Sent` (conversations where user sent at least one message), `Archived`, `Labels` (custom user labels migrated from SMF `pm_labels` + create/rename/delete).
  - Conversation list: Unread indicator dot, participant avatars/names, subject, message count, snippet, label pills, last message timestamp.
  - Conversation thread view (`/messages/{id}`): Chronological messages with classic compact author header, rendered body (`markdown` or `smf_bbcode`), reply box at bottom, `Add Participant` (if enabled; sets `joined_at_pm_id` to current latest message ID so new participants cannot read prior messages unless explicitly included), `Apply Labels`, `Archive`, `Leave Conversation`, and `Report PM` (exposes *only* the reported message + context to staff upon explicit user report).
- **Unread Tracking:** Cutoff-safe `last_read_pm_id` per `(conversation_id, user_id)`.

### 4.9 Notifications & Mentions (`/notifications`)
- **Wave:** W2.
- **Bell Popover (HTMX):** Shows latest 10 notifications with unread highlight, "Mark all read", and "View all".
- **Event Kinds:** `@mention`, `quote`, `reply_to_watched_topic`, `new_topic_in_watched_board`, `pm_received`, `warning_issued`, `post_approved`, `report_assigned`.
- **Preferences:** Per-kind toggles for `In-App`, `Immediate Email`, or `Daily/Weekly Digest` (email delivery activates in Wave 3).

### 4.10 Moderation Suite (`/mod/*`)
- **Wave:** W2.
- **Inline Topic & Post Actions:**
  - **Lock / Unlock**, **Sticky / Unsticky**, **Approve / Unapprove**.
  - **Move Topic:** Select destination board; option to leave a short-lived or permanent "Moved" redirect stub, and optional PM/notification to topic author.
  - **Split Topic:** Select specific posts (or "this post and all following posts") → create new topic in same or different board with new title; preserves post IDs and updates topic/board counters cleanly.
  - **Merge Topics:** Enter target topic ID/URL → merges posts chronologically into target topic, sets `legacy_id_map` or HTTP `301` redirect from closed source topic ID to target topic, recalculates counters.
  - **Soft-Delete / Restore / Recycle Bin / Hard Purge:** Soft-delete sets `deleted_at`, `deleted_by`, `delete_reason` (or moves to configured Recycle Bin board if site policy selects Recycle Bin mode). Admins (or explicitly permitted senior mods) can Hard Purge permanently with typed confirmation.
- **Moderation Center (`/mod/*`):**
  - `Dashboard`: Counts of pending approvals, open reports, recent warnings, active bans, and latest mod log entries.
  - `Approval Queue (/mod/approval)`: Unapproved topics, unapproved posts, and pending user registrations (when `registration_mode = 'approval'`), with Approve / Reject+Reason / Delete actions.
  - `Reports Queue (/mod/reports)`: Open vs Closed reports, reporter reason, post/PM snapshot, quick actions (Resolve, Dismiss, Warn Author, Delete Post), and internal staff comments (`mod_report_comments`).
  - `Warnings (/mod/warnings)`: Issue warning (points + public/private reason + optional PM notice), view user warning history, auto-mute/ban thresholds (configurable).
  - `Bans (/mod/bans)`: Create/edit/expire ban groups with rules (`user_id`, `email_pattern`, `ip_cidr`), full ban vs posting-only ban ("read-only timeout").
  - `Revision Diffs (/posts/{id}/revisions)`: Side-by-side or unified text diff between `post_revisions` entries.
  - `Audit Log (/mod/audit)`: Filterable immutable log of all mod/admin actions (`actor`, `action`, `target`, `timestamp`, `IP`, `JSON metadata`).

### 4.11 Admin Panel (`/admin/*`)
- **Wave:** W2 (essential settings, boards, groups, permissions, users) / W3 (complete diagnostics, mail/jobs, plugins, webhooks, maintenance).
- **Sections:**
  - `Dashboard`: App version, DB health, queue depth (`jobs`), storage disk usage, quick links.
  - `Site Settings`: General (site name, description, `allow_guest_access`, registration mode, default post format, timezone), Content & Uploads (max attachment size, allowed extensions, edit grace window, signature limits), Security (session TTL, 2FA policy, rate limits), Mail/SMTP (Wave 3).
  - `Categories & Boards`: Drag/order categories & nested sub-boards, set board description, permission profile, redirect URL, `count_posts`, and board-specific moderators.
  - `Groups & Permissions`: Create/edit membergroups (role groups & post-count groups), badge color, staff/admin flags, and visual **Permission Profiles Matrix** (`allow` / `inherit` / `deny` across all board permissions) plus a **"Test / Preview Effective Permissions"** tool for any `(group_set, board)` combination.
  - `Users & Invites`: Search users, create user manually, edit groups/status/verify email, activate/deactivate, manage `invite_codes` (generate, revoke, inspect usage).
  - `Custom Profile Fields & Smileys`: Define/reorder custom profile fields; manage smiley codes, images, and toolbar visibility.
  - `Themes (/admin/themes)`: Inspect installed themes and `theme.toml` manifests, set site default theme and color scheme, toggle which themes are user-selectable, configure optional per-board theme overrides, launch admin live preview (`?preview_theme={id}`), and hot-reload disk themes without restarting the server.
  - `Plugins & Webhooks (W3)`: View compiled-in plugins, toggle enabled state & plugin settings; create/test/rotate secrets for outgoing HMAC-SHA256 webhooks and inspect recent delivery logs.
  - `Maintenance & Diagnostics (W3)`: Re-render `body_html_cache` (when `render_version` bumps), rebuild FTS `search_tsv`, recalculate board/topic/user counters, inspect failed background jobs, view import/parity summary.

---

## 5. Multi-Theme Engine & Frontend Contract

Boardwright is built from day one to support **multiple distinct themes**—ranging from clean, modern SMF-style forum layouts (`default`) to radically styled retro BBS / ANSI / CRT themes—without risking broken admin workflows or brittle template upgrades.

### 5.1 Theme Discovery, `theme.toml` Manifest & Inheritance
- **Locations:**
  - The built-in `default` theme is embedded in the binary via `include_dir` (from `themes/default/`).
  - Boardwright also ships an official starter **`retro-bbs`** theme (monospace CRT `amber-crt` / `green-phosphor` / `ansi-16` schemes, ASCII/CP437 `macros/icons.html`, box-drawing borders) to dogfood and verify the multi-theme engine end-to-end.
  - Additional themes live on disk under `{theme.themes_dir}/<theme_id>/` (default `./themes/<theme_id>/`), and a disk `themes/default/` directory can also override individual files of the built-in default theme.
- **Manifest (`theme.toml`):** Every theme declares metadata, compatibility, inheritance, color schemes, and entrypoints:

```toml
id = "retro-bbs"
name = "Retro BBS"
version = "1.0.0"
author = "Boardwright Contributors"
description = "Fixed-width terminal / ANSI bulletin-board layout"
extends = "default"          # Optional parent theme ID; defaults to "default"
engine_compat = "1"          # Must match Boardwright theme ViewModel contract v1

color_schemes = ["amber-crt", "green-phosphor", "ansi-16", "paper-terminal"]
default_color_scheme = "amber-crt"

[assets]
stylesheets = ["assets/theme.css"]
scripts = ["assets/theme-extras.js"] # Optional; core app.js + htmx remain available

[overrides]
smileys_dir = "assets/smileys"       # Optional theme-specific smiley icons
```

- **Inheritance & Lookup Chain:**
  - At load time, Boardwright validates `extends` chains (rejecting cycles and missing parents).
  - For any requested template path (e.g., `partials/post_card.html`), MiniJinja resolves across `active_theme` → `parent_theme` → … → embedded `default`.
  - A retro BBS theme only needs to override `assets/theme.css`, `layouts/base.html`, `macros/icons.html`, and key forum views (`pages/board_index.html`, `pages/board_view.html`, `pages/topic_view.html`, `partials/post_card.html`) while safely inheriting complex forms (`/settings/*`, `/mod/*`, 2FA setup) across Boardwright releases.
- **Canonical Template Hierarchy:**
  - `layouts/base.html` — HTML shell, `<head>`, nonce-protected anti-FOUC theme/scheme snippet, top nav, breadcrumbs, `#bw-flash`, `{% block content %}`, footer, HTMX/core JS tags.
  - `pages/*.html` — Full page views extending `layouts/base.html`.
  - `partials/*.html` — Reusable fragments (`post_card.html`, `topic_row.html`, `pagination.html`, `composer.html`, `notifications_popover.html`) used for both full SSR and HTMX partial responses.
  - `macros/ui.html` — `url_for()`, `asset_url()`, `theme_asset_url()`, `badge()`, `avatar()`, `timeago()`, `plugin_slot(slot_name)`.
  - `macros/icons.html` — Swappable icon macro layer (see Section 5.4).
- **Hot-Reload:** Loaded themes reside in an `ArcSwap<ThemeRegistry>`, allowing `/admin/themes` ("Reload Themes"), `SIGHUP`, or CLI subcommands to re-read disk manifests and templates cleanly with zero downtime.

### 5.2 Theme Resolution Precedence & Admin Isolation
For every HTML response, the active `(theme_id, color_scheme)` is resolved in strict order:
1. **Admin Live Preview (Admins Only):** `?preview_theme={theme_id}` (and optional `?preview_scheme={scheme_id}`) when the authenticated user has `is_admin = true` and the target theme exists in `ThemeRegistry`. Ignored for non-admins.
2. **Admin Panel Isolation (`/admin/*`):** Routes under `/admin/*` **always** render using the built-in `default` theme (respecting only the user's `light`/`dark`/`auto` scheme preference) so a buggy or experimental custom theme can never break admin controls or lock operators out.
3. **Board-Level Override:** If rendering a board or topic whose `boards.override_theme_id` is set:
   - When `boards.lock_override_theme = true`, that board forces its configured theme (e.g., an "ANSI Art / Retro Corner" sub-board).
   - Otherwise, it acts as the default for users who haven't explicitly picked a personal theme.
4. **User Preference:** If `theme.allow_user_selection = true`, use the authenticated user's `users.theme_id` (when installed and enabled) and `users.color_scheme` (validated against that theme's `color_schemes`, falling back to `theme.default_color_scheme`).
5. **Site Default:** `settings['theme.default_id']` and `settings['theme.default_color_scheme']` (defaults: `"default"` and `"auto"`).

### 5.3 Arbitrary Named Color Schemes & CSS Tokens
- Themes are not limited to `light`/`dark`; each theme defines its own `color_schemes` list in `theme.toml` (e.g., `default` declares `["auto", "light", "dark"]`; a retro BBS theme can declare `["amber-crt", "green-phosphor", "ansi-16", "paper-terminal"]`).
- Rendered onto `<html>` as `data-theme-id="{theme_id}" data-color-scheme="{resolved_scheme}"`.
- A tiny CSP-nonce-protected inline `<head>` script resolves `"auto"` (`prefers-color-scheme`) and syncs `localStorage` overrides before first paint to prevent FOUC.
- **Semantic CSS Custom Properties (`--bw-*`):** `themes/default/assets/theme.css` defines all layout and color tokens so themes that only want a palette/typography restyle can override tokens cleanly without replacing templates:
  - Surfaces: `--bw-bg-page`, `--bw-bg-surface`, `--bw-bg-subtle`, `--bw-bg-elevated`, `--bw-bg-unread-tint`
  - Borders: `--bw-border-subtle`, `--bw-border-strong`
  - Text: `--bw-text-primary`, `--bw-text-secondary`, `--bw-text-muted`, `--bw-text-inverse`
  - Brand & Semantic: `--bw-accent`, `--bw-accent-hover`, `--bw-danger`, `--bw-warning`, `--bw-success`, `--bw-info`
  - Code & Quotes: `--bw-quote-bg`, `--bw-quote-border`, `--bw-code-bg`, `--bw-code-border`
  - Typography & Layout: `--bw-font-sans`, `--bw-font-mono`, `--bw-container-max` (`1220px`), `--bw-author-col-width` (`170px`), `--bw-radius-sm`, `--bw-radius-md`

### 5.4 Swappable Icon Macro Layer (`macros/icons.html`)
All UI status/action icons render through a unified macro `icons::icon(name, label)` instead of hardcoded inline SVGs inside page templates:
- Canonical icon names: `unread`, `read`, `sticky`, `locked`, `poll`, `quote`, `edit`, `delete`, `restore`, `report`, `search`, `bell`, `pm`, `attach`, `external`, `user`, `mod`, `admin`, `theme`.
- Clean SMF-style themes emit crisp inline SVGs (`aria-hidden="true"` + visually-hidden or `aria-label` text).
- Retro BBS themes can override only `macros/icons.html` to emit ASCII / CP437 / ANSI glyphs (`[NEW]`, `[PIN]`, `[LOCK]`, `[?]`, `>>`, `[*]`) while preserving accessible labels.

### 5.5 Stable Template Context (`ViewModel`) & DOM/HTMX Contract
- Rust handlers pass typed, presentation-agnostic `ViewModel` structs (`engine_compat = "1"`) to MiniJinja—never raw SQL rows or HTML strings (other than sanitized `body_html_cache` / `signature_html_cache`).
- To ensure HTMX swaps, plugins, and core JS work across radically different HTML structures (modern grid, classic `<table>`, or `<pre>`-styled terminal BBS themes), every theme extending `default` must preserve these required DOM IDs and `data-bw-*` hooks:
  - **Required IDs:** `#bw-flash` (alert/toast container), `#bw-nav-unread` (unread count badge), `#bw-nav-notifs` (notification badge), `#bw-nav-pms` (PM badge), `#bw-post-list` (topic post container), `#post-{id}` (individual post article), `#bw-poll-{id}` (poll card), `#bw-composer-preview` (live preview target).
  - **Required JS Hooks:** `data-bw-lightbox` (attachment gallery triggers), `data-bw-composer` (editor form), `data-bw-quote` / `data-bw-multiquote` (quote triggers), `data-bw-spoiler` (collapsible spoiler toggle), `data-bw-copy-code` (code block copy button), `data-bw-theme-picker` (quick scheme switcher).

### 5.6 HTMX Request/Response Contract
- Handlers detect HTMX requests via the `HX-Request: true` header.
- **Dual-mode handlers:**
  - Normal browser request → renders full `pages/*.html` or returns `303 See Other` redirect (PRG pattern).
  - `HX-Request: true` → renders only the targeted `partials/*.html` fragment using the active resolved theme, plus optional `hx-swap-oob="true"` fragments targeting `#bw-nav-*` and `#bw-flash`.
- **CSRF Header:** `layouts/base.html` sets `<meta name="csrf-token" content="...">` and attaches an `htmx:configRequest` listener sending `X-CSRF-Token` on all non-GET HTMX requests (alongside hidden `_csrf` form inputs for no-JS POSTs).
- **Error Handling:** `422 Unprocessable Entity` / `400` validation errors return re-rendered form fragments with inline field errors; `401` on HTMX triggers `HX-Redirect` to `/login`.

### 5.7 Minimal Vanilla JS Budget
Custom JS in `themes/default/assets/app.js` stays small, dependency-free, and bound via `data-bw-*` attributes:
1. Theme / color-scheme quick switcher + `localStorage` / server preference sync.
2. Image attachment Lightbox (keyboard Esc/Left/Right, swipe/buttons).
3. Composer enhancements: toolbar wrap/insert, `@mention` typeahead, Multi-Quote `localStorage` tray, debounced draft autosave, drag-drop upload.
4. Code-block "Copy" button & spoiler toggle accessibility (`aria-expanded`).
5. Relative `<time>` localization + exact timestamp tooltips.

### 5.8 Theme Asset Serving Security
- Theme assets served at `{base_path}/themes/{theme_id}/assets/{*path}` resolve against the active theme's asset directory (falling back along its `extends` chain).
- Paths are canonicalized and verified to remain strictly inside the resolved theme's `assets/` root directory (blocking `..` traversal, null bytes, and symlinks escaping the theme root) with `Cache-Control: public, max-age=3600` (or `immutable` when `?v={theme_version}` is present).

---

## 6. Feature Wave Matrix

| Feature Area | Wave 1 (`v0.1` Archive) | Wave 2 (`v0.5` Beta) | Wave 3 (`v1.0` Prod) | Post-v1.0 |
|---|---|---|---|---|
| Board Index, Sub-boards, Topic List, Numbered Pagination, `/recent` | Yes | Yes | Yes | — |
| Post View (left author pane / mobile top bar), Lightbox, Attachments | Yes | Yes | Yes | — |
| `bw-bbcode` + `ammonia` Rendering & Cached HTML | Yes | Yes | Yes | — |
| PostgreSQL FTS Permission-Filtered Search | Yes (public/basic) | Yes (full perms/filters) | Yes | — |
| Legacy SMF URL Redirects & `base_path` Subpath Support | Yes | Yes | Yes | — |
| Multi-Theme Engine (`theme.toml`, Inheritance, Named Schemes, `macros/icons.html`) | Yes (core engine + `default`) | Yes (+ user/board switcher, `/admin/themes` reload) | Yes (+ official starter `retro-bbs` theme) | — |
| `bw-embeds` First-Party Plugin | Yes (basic cards) | Yes | Yes (fallback cache polish) | — |
| Auth (Argon2id + SMF rehash), Sessions, CSRF, TOTP 2FA | — | Yes | Yes | — |
| Registration Modes (`open`, `approval`, `invite_only`, `closed`) | — | Yes | Yes | — |
| Private-Forum Mode (`allow_guest_access = false`) + RSS/Atom Private Feed Tokens | — | Yes | Yes | — |
| Posting, Markdown + BBCode Toggle, Clipboard Image Paste, Multi-Quote, Drafts, Live Preview | — | Yes | Yes | — |
| Curated Per-Board Topic Prefixes & Per-Topic Ignore/Mute | — | Yes | Yes | — |
| Edit History (`post_revisions`) & Soft-Delete / Recycle Bin | — | Yes | Yes | — |
| Cutoff-Safe Read State (`/unread`, `/unread/replies`, Mark Read) | — | Yes | Yes | — |
| Polls (voting, change vote), PMs (threaded + labels), Notifications | — | Yes | Yes | — |
| User Profiles (rich + custom fields), User Ignore (posts/PMs/quotes) & Settings | Read-only basic | Full interactive | Full | — |
| `bw-bookmarks` First-Party Plugin | — | Yes | Yes | — |
| Moderation Suite (split/merge/move/topic reply bans/reports/warnings/bans/audit) | — | Yes | Yes | — |
| Admin Panel (Essential: settings/boards/groups/perms/users) | — | Yes | Full + Diagnostics | — |
| SMTP Mail Queue, Digests & Background Jobs | — | — | Yes | — |
| `bw-activity` First-Party Plugin | — | — | Yes | — |
| Stabilized Plugin API, Drop-In WASM Plugins (`extism`) & Outgoing Signed Webhooks | — | — | Yes | — |
| Incremental Delta SMF Importer & `boardwright setup` / Docker | — | — | Yes | — |
| `bw-reactions`, Live SSE/WS Updates, ActivityPub | — | — | — | Yes |
