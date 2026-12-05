# Boardwright — v1.1 "Beyond Classic Forum" Specification

> **Status:** Complete (`Wave 1` & `Wave 2` implemented and verified with integration tests)
> **Scope:** Differentiating community ergonomics, privacy, knowledge preservation, and modern authentication that go beyond SMF, phpBB, XenForo, and Discourse while strictly preserving [NON_GOALS.md](../NON_GOALS.md) (fast chronological SSR + HTMX, PostgreSQL-only, zero SPA bloat, zero third-party lock-in).

---

## Wave 1 — Signature Differentiators (Complete)

### 1. Threadmarks, Reader Mode, Thread Gallery & In-Thread Search / Author Filter
Long-lived threads (build logs, homelab guides, technical megathreads) stay chronological by default while gaining precision navigation:
- **Threadmarks (`topic_threadmarks` table):**
  - Topic authors (with `topic.edit_own` or `topic.threadmark_own`) and staff (`mod.moderate_board`) can mark milestone posts with a short label (e.g., `"Build Log Day 1"`, `"Wiring Diagram"`) and optional category (`"Milestone"`, `"Update"`, `"Media"`).
  - Topic view surfaces a compact **Threadmarks** jump drawer (ordered chronologically by `post_id ASC`) plus a **`?reader=1`** **Reader Mode** displaying only threadmarked posts sequentially with clean navigation back to full thread context.
- **In-Thread Filtering Toolbar (`GET /topics/{id}-{slug}` query params):**
  - **`?q=<terms>`** — Permission-safe PostgreSQL FTS scoped strictly to the current `topic_id`.
  - **`?author=<user_id>`** (and one-click **OP Only** button) — Shows only posts by that author in chronological order.
  - **`?gallery=1`** (**Thread Gallery**) — Shows only posts containing attachments/images in a responsive gallery grid with direct jump links to each parent post.

### 2. Highlight-to-Quote, Cross-Page Multi-Quote, Server-Saved Drafts & EXIF-Safe Paste Upload
- **Cross-Device Auto-Saved Drafts (`post_drafts` table):**
  - Unique per `(user_id, scope_kind, target_id)` where `scope_kind IN ('new_topic', 'reply', 'pm')`.
  - Progressive-enhancement JS auto-saves composer content every few seconds (`POST /drafts/save`, CSRF-protected) and restores automatically when reopening the same topic/board composer from any device. Deleted automatically on successful post submission or explicit Discard (`POST /drafts/delete`).
- **Highlight-to-Quote & Cross-Page Multi-Quote Tray (`app.js`):**
  - Highlighting text inside `.bw-post-body` displays a subtle floating **`Quote selection`** button that appends a cleanly attributed Markdown/BBCode quote to the quick-reply box.
  - Clicking **`+ Quote`** on posts across multiple pages queues them in a persistent Multi-Quote tray (`localStorage`) with a one-click **`Insert Quotes (N)`** action in the composer.
- **Clipboard Paste (`Ctrl+V`) & Drag-Drop Upload with Lossless EXIF/GPS Stripping (`bw-core::media`):**
  - Pasting or dragging images onto the composer textarea uploads immediately to `POST /attachments/upload` and inserts an inline link/attachment ID.
  - **Automatic Metadata Stripping:** Every uploaded JPEG (`APP1`–`APP15` except `APP0`/`APP14`, `COM`), PNG (`eXIf`, `tEXt`, `zTXt`, `iTXt`, `tIME`), and WebP (`EXIF`, `XMP `) is losslessly stripped of GPS coordinates, camera serial numbers, and embedded metadata before hashing and storing in `BlobStore`.

### 3. Internal Backlinks ("Mentioned In...") & Per-Board Accepted Solution Mode
- **Wiki-Grade Internal Backlinks (`topic_backlinks` table):**
  - On post creation and edit, `bw-web` extracts internal forum links (`/topics/{id}...` and `/posts/{id}`), resolves their `target_topic_id`, and upserts `(source_post_id, source_topic_id, target_topic_id)`.
  - On `topic_view`, Boardwright queries backlinks strictly filtered by the viewer's `allowed_boards` RBAC set (zero private-board title leakage!) and renders a collapsible **"Referenced in N other topics"** panel.
- **Per-Board Accepted Solution Mode (`boards.enable_solutions`, `topics.solution_post_id`):**
  - Enabled per board in `/admin/boards` (ideal for Help, Support, or Q&A boards).
  - Topic OP or board moderators can click **Mark as Solution** (`POST /topics/{id}/solution`) on any reply.
  - Renders a highlighted **Accepted Solution** summary banner right under Post #1 with a one-click jump to the winning post, plus `Solved` / `Unsolved` filter pills on `board_view`.

### 4. Passkeys (WebAuthn), Topic Slow Mode & Static "Time Capsule" Archive Export
- **Self-Hosted Passkeys / Hardware Security Keys (`user_passkeys`, `webauthn_challenges`, `bw-core::webauthn`):**
  - Pure-Rust WebAuthn Level 2/3 Relying Party verification (`ring` + `ciborium`, zero OpenSSL dependency), supporting **ES256 (P-256)**, **ES384 (P-384)**, and **RS256**.
  - Enforces exact `origin`, `rpIdHash`, single-use database-backed challenges, `UP` flag, and monotonic `sign_count` anti-cloning checks.
  - Members enroll and revoke named passkeys in `/settings/account` (`POST /auth/passkeys/register/{start,finish}`, `POST /auth/passkeys/{id}/delete`) and sign in passwordlessly on `/login` (`POST /auth/passkeys/login/{start,finish}`).
- **Per-Topic Slow Mode (`topics.slow_mode_seconds`):**
  - Moderators can set a per-topic reply cooldown (e.g., `60s`, `300s`, `600s`, `3600s`, or `0` to disable) from Topic Tools without locking the thread.
  - Enforced server-side in `reply_create_post` (staff exempt), returning a clear remaining wait duration when a member posts faster than the slow-mode interval.
- **Static "Time Capsule" Archive Export (`boardwright archive export`):**
  - CLI command exporting public (guest-readable) boards, topics, rendered sanitized posts, and referenced attachments into a self-contained static HTML directory (`index.html`, `boards/`, `topics/`, `assets/`, `media/`) that works directly off disk (`file://`), GitHub Pages, or S3 forever with zero server or database required.

---

## Wave 2 — Ergonomics, Reactions, Probation & Portability (Complete)

1. **Optional Non-Intrusive Live Updates (`GET /events/stream` SSE):** In-process `tokio::sync::broadcast` event stream surfacing *"N new replies — Click to reload"* banners and live notification badge increments without Redis, WebSockets, or scroll hijacking; enforces `board.view` RBAC on `topic_id` subscriptions.
2. **`bw-reactions` First-Party Plugin + Custom Smiley Pack Manager:** Admin-configurable post reactions (`plg_reactions_types`, `plg_reactions_posts`, `POST /plugins/reactions/toggle`, `POST /admin/reactions`) and `.zip` smiley pack upload (`POST /admin/smileys/pack` with EXIF stripping and `GET /assets/smileys/{filename}` serving).
3. **Zero-Config Command Palette (`Ctrl+K` / `/`) & `j`/`k` Post Navigation:** RBAC-filtered `GET /api/palette` endpoint powering an accessible `<dialog>` jump palette across boards, Unread, Bookmarks, Mod, and Admin tools plus `j`/`k` post navigation.
4. **New-Member Probation & Private Staff Notes:** Configurable `security.probation_post_threshold` and `security.probation_block_links` auto-holding posts for approval until a member graduates (`post_count >= threshold`), plus strictly staff/admin-only `staff_notes` on user profiles and topics (`POST /mod/notes`, `POST /mod/notes/{id}/delete`).
5. **Self-Serve "Download My Data" Export:** Async `jobs`-powered (`user.export_data`) ZIP archive (`profile.json`, `posts.json`, `pm_messages.json`, `README.txt`) stored in `BlobStore` with strict owner-only download (`POST /settings/account/export`, `GET /settings/account/export/{id}`).
