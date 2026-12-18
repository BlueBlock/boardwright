# 02 — Authentication, RBAC & Security Specification

This specification defines Boardwright's identity model, password verification & legacy SMF rehash pipeline, TOTP two-factor authentication, session & CSRF design, registration modes, RBAC permission evaluation, private-forum isolation, bans, rate limiting, and HTTP security headers.

---

## 1. Identity Model & Account States

### 1.1 User Identifiers
Boardwright strictly separates login identity from public presentation:

| Field | Uniqueness / Normalization | Mutable? | Purpose & SMF Mapping |
|---|---|---|---|
| `id` | `BIGINT` identity PK | No | Preserves imported SMF `id_member` |
| `username` | Case-insensitive unique (`CITEXT` or `LOWER(username)` unique index) | Admin-only (with caution) | Immutable login handle; maps from SMF `member_name`. **Required** for `smf_sha1` verification |
| `display_name` | Non-unique (unless admin enables uniqueness), `1..=64` chars | Configurable (`profile.change_display_name`) | Shown on posts/profiles; maps from SMF `real_name` |
| `email` | Case-insensitive unique (`LOWER(email)` unique index) | User via email-verification flow | Login alias, password resets, notifications |

- **Username rules (new registrations):** `3..=32` characters, `[A-Za-z0-9._-]`, must start with alphanumeric, trimmed of leading/trailing whitespace. Imported usernames that predate stricter rules remain valid for login.
- **Virtual Guest Identity:** Unauthenticated requests have `CurrentUser = None` and evaluate permissions strictly against the built-in `Guests` group (`id = -1` / `Guests` role).

### 1.2 Account Lifecycle States
User accounts carry both a lifecycle `status` and ban state (`is_banned` / active `bans` match):

| State | Can Log In? | Visible in `/members` & Profiles? | Behavior |
|---|---|---|---|
| `pending_email` | **No** | No (staff only) | Created via `open` registration when `require_email_verification = true`; user must verify email token first |
| `pending_approval` | **No** | No (staff only) | Created via `approval` registration (or after email verification if both enabled); awaits `/mod/approval` |
| `active` | **Yes** | Yes (if permitted) | Normal active account |
| `deactivated` | **No** | Configurable (`[Deactivated]` / preserved post attribution) | Soft-disabled by user or admin; all sessions revoked immediately |
| `banned` (`full` ban) | **No** | Profile preserved (optional badge) | Blocked at login and active-session middleware; displays public `bans.reason` and expiry |

---

## 2. Authentication, Password Hashing & Transparent SMF Rehash

### 2.1 Login Flow (`POST /login`)
1. Normalize input `identifier` (trim whitespace).
2. Look up user by `LOWER(username) = LOWER($1) OR LOWER(email) = LOWER($1)` (with `username` match prioritized if a legacy account somehow collided).
3. **Anti-Enumeration & Timing Parity:**
   - If no matching user exists, run a dummy `Argon2id` verification against a constant dummy hash so response latency matches a real check, then return generic `"Invalid username/email or password."` (`401`/`422`).
   - Do **not** reveal whether the account is `pending_email`, `pending_approval`, or `deactivated` until password verification succeeds (or return neutral messaging for invalid credentials).
4. **Password Scheme Verification (`users.password_scheme`):**
   - `argon2id`: Verify with the `argon2` crate.
     - Baseline parameters for new hashes: `Argon2id` v`0x13`, `m_cost = 19456` KiB (19 MiB), `t_cost = 2`, `p_cost = 1`, 16-byte random salt, 32-byte tag (OWASP recommended baseline; tunable upward via config).
   - `smf_bcrypt`: Verify `$2y$`, `$2b$`, or `$2a$` hash via the `bcrypt` crate.
   - `smf_sha1`: Legacy SMF 2.0 salted SHA-1 format:
     - Compute `digest = hex_lowercase(sha1(lowercase_utf8(user.username) + raw_password_bytes))`.
     - Compare `digest` against `users.password_hash` using constant-time equality (`subtle::ConstantTimeEq`).
     - **Critical rule:** Must use `user.username` (`member_name`), **never** `display_name` or `email`, even if the user typed their email into the login box.
   - `disabled`: Always reject password login (e.g., locked system/placeholder accounts).
5. **Buffer Hygiene & Transparent Upgrade:**
   - Wrap submitted plaintext password in `Zeroizing<String>` so secrets are wiped from memory promptly.
   - If verification succeeds and `password_scheme != 'argon2id'` (or existing `argon2id` params are weaker than current configured minimum), immediately hash the verified plaintext password with `Argon2id` and update `users.password_hash`, `users.password_scheme = 'argon2id'`, and `users.password_updated_at = NOW()` inside the login flow before clearing the buffer.
6. **Account Gate Check:**
   - Check lifecycle status (`pending_email`, `pending_approval`, `deactivated`) and active `full` bans (user ID, email pattern, or client IP). If blocked, refuse session creation and show the specific status/ban reason *only after* password verification succeeded.
7. **2FA Check:**
   - If `user_totp.enabled = true`, issue a short-lived pending 2FA challenge token and redirect to `/2fa`.
   - Else if any group the user belongs to has `require_2fa = true` and `user_totp.enabled = false`, create a **restricted enrollment session** (`2fa_enrollment_required = true`) that redirects every route to `/settings/account/2fa-setup` until TOTP enrollment is completed.
   - Otherwise, create an authenticated session (Section 4) and update `users.last_login_at`.

### 2.2 Password Policy & Reset Flow
- **Password Policy:** Minimum `10` characters, maximum `128` bytes (bounded to prevent DoS in hashing), checked against a lightweight common-password blocklist or minimum entropy sanity check. No brittle arbitrary symbol/uppercase composition rules.
- **Password Reset (`/password-reset`):**
  1. User enters email; server **always** returns the same neutral confirmation message ("If an account matches that email, reset instructions have been sent.") regardless of whether the email exists.
  2. When a matching active account exists, generate a 256-bit cryptographically random token, store `SHA-256(token)` in `auth_tokens` (`purpose = 'password_reset'`, `expires_at = NOW() + 1 hour`), and enqueue reset email via `jobs` (Wave 3; or admin-issued one-time reset link in Wave 2).
  3. Consuming the token (`POST /password-reset/confirm`) atomically sets `used_at = NOW()` (`WHERE used_at IS NULL AND expires_at > NOW()`), updates `password_hash` (`argon2id`), and **revokes all active sessions** for that `user_id`.

---

## 3. TOTP Two-Factor Authentication (2FA)

### 3.1 TOTP Standard & Replay Protection
- **Standard:** RFC 6238 TOTP, `SHA-1` (maximum authenticator-app compatibility), `6` digits, `30`-second step, allowing `±1` step (`±30s`) clock skew on verification.
- **Replay Guard:** Store `user_totp.last_used_time_step`. Any submitted TOTP code whose matched time step is `<= last_used_time_step` is rejected, preventing reuse of the same 6-digit code within its validity window.
- **At-Rest Secret Encryption:**
  - `user_totp.secret_encrypted` stores AEAD-encrypted (`XChaCha20-Poly1305` or `AES-256-GCM`) raw TOTP secret bytes bound with `user_id` as AAD, prefixed with key version (`v1:...`) derived from `security.totp_encryption_key`.
- **QR Code Generation:** Rendered server-side as inline `<svg>` (using the `qrcode` crate) directly on `/settings/account/2fa-setup`—never sent to external QR-code APIs.

### 3.2 Recovery Codes
- On 2FA activation (and on explicit step-up regeneration requiring current password + valid 6-digit TOTP code), generate **10 single-use recovery codes** (e.g., `XXXX-XXXX-XXXX`, 60+ bits of CSPRNG entropy each).
- Display them once to the user, and show the remaining unused code count on `/settings/account`.
- Store only user-bound `HMAC-SHA256` (`bw:recovery:v2:{user_id}:`) digests in `user_totp_recovery_codes` (`used_at` nullable), verifying across all keys in `totp_keyring` (plus legacy `v1` digests) so key rotation never invalidates existing codes. Consuming a recovery code marks `used_at = NOW()` atomically.

### 3.3 Pending 2FA Challenge, Lifecycle & Enforcement
- **Setup Idempotency & Step-Up Disable:**
  - `GET /settings/account/2fa-setup` refuses to overwrite or disable an already-enabled 2FA secret (redirecting to `/settings/account`; enforced both in handler and via `WHERE user_totp.enabled = FALSE` in SQL), and reuses an existing unconfirmed pending secret across page reloads so scanned QR codes stay in sync.
  - Enabling 2FA revokes pre-2FA sessions, rotates the current session cookie, and writes an `audit_log` entry (`user.totp_enabled`).
  - Self-service `disable_2fa` requires step-up verification (current password + valid 6-digit TOTP or recovery code), atomically clears TOTP/recovery/pending records, revokes other sessions, rotates the session cookie, and writes `user.totp_disabled`.
- **Pre-Auth Challenge (`/2fa`):**
  - After valid password login on a 2FA-enabled account, revoke any prior pending challenges for that user and issue a short-lived `HttpOnly; SameSite=Strict` host-only pending challenge cookie (`__Host-bw_2fa_pending` on HTTPS root, `__Secure-bw_2fa_pending` on HTTPS subpath, `bw_2fa_pending` on HTTP dev) backed by a server record (`expires_at = NOW() + 5 minutes`, `attempts = 0`). Clear the cookie immediately on completion, lockout, or expired/invalid challenge.
  - Maximum `5` failed TOTP/recovery attempts per pending challenge (`WHERE attempts < 5`), combined with both per-IP throttling and persistent per-account escalating lockout (`2fa_acct:{user_id}`) across challenges. Re-verify active status, full bans, and IP allowlist before granting the session.
- **Per-Group Enforcement (`groups.require_2fa`):**
  - Admins can flag any group (e.g., `Administrators`, `Global Moderators`) with `require_2fa = true`.
  - Users in any `require_2fa` group who do not yet have 2FA enabled receive a **restricted enrollment session**: middleware allows only `/settings/account/2fa-setup`, `/logout`, and `/assets/*`, redirecting all other requests to `/settings/account/2fa-setup`.
- **Emergency Admin 2FA Reset:**
  - An Admin can disable 2FA on a locked-out user's account after **re-entering the admin's own password**.
  - Action atomically deletes TOTP, recovery codes, pending challenges, and **revokes all active sessions** for the target user, and writes an immutable `audit_log` entry (`action = 'admin.user.reset_2fa'`).

---

## 4. Sessions, Cookies & CSRF Protection

### 4.1 Server-Side Session Storage
- **Token Generation:** 32 random CSPRNG bytes (`256` bits), base64url-encoded in the `bw_session` cookie.
- **Database Storage:** `sessions.id` stores `SHA-256(raw_cookie_token)` as `BYTEA` PK—never the raw token, so read-only DB dumps cannot hijack active sessions.
- **Cookie Attributes:**
  - `Name`: `__Host-bw_session` when `base_path == ""` and HTTPS is enabled, `__Secure-bw_session` when deployed on an HTTPS subpath (e.g. `/forum`), or `bw_session` on plain HTTP local dev.
  - Strictly host-only (never emits a `Domain=` attribute), `HttpOnly = true`, `SameSite = Lax`, `Secure = true` (auto-enabled when canonical public URL is `https://`), `Path = "{base_path}/"` (or `"/"` when `base_path == ""`).
  - Cookie clearing emits both `Max-Age=0` and `Expires=Thu, 01 Jan 1970 00:00:00 GMT` with matching `Path`/`SameSite`/`Secure` attributes, and never overrides a fresh `Set-Cookie` issued by the same response.
  - Every response carrying `Set-Cookie` unconditionally emits `Cache-Control: private, no-store` and `Vary: Cookie` (even in public-forum mode).
- **Lifetimes & Rolling Refresh:**
  - Standard login: `24 hours` idle TTL, `7 days` absolute max lifetime (`hard_expires_at`).
  - "Remember me" checked: `30 days` idle TTL, `90 days` absolute max lifetime (`hard_expires_at`).
  - **Write-Amplification Guard:** Refresh `sessions.expires_at` and `sessions.last_seen_at` in PostgreSQL at most once per `1 hour`, and re-emit `Set-Cookie` with updated `Max-Age` capped at `hard_expires_at` so active browser cookies stay in sync with sliding DB expiry (and update `users.last_active_at` at most once per `5 minutes` for online tracking).
- **Rotation & Immediate Revocation:**
  - Always mint a fresh session ID on login, 2FA completion, and password change (anti-session-fixation).
  - Immediately delete/revoke matching `sessions` rows on: explicit logout, user deactivation, `full` ban creation, password change/reset ("revoke all other sessions" on change; revoke all on reset), and admin 2FA reset.

### 4.2 CSRF Protection
Every state-changing request (`POST`, `PUT`, `PATCH`, `DELETE`) requires two independent checks:
1. **Per-Session Synchronizer Token:**
   - Each session holds a random 256-bit `csrf_secret`.
   - Submitted via hidden `_csrf` form parameter (for standard HTML forms) OR `X-CSRF-Token` request header (sent automatically by HTMX via `<meta name="csrf-token">`).
   - Verified with constant-time comparison. Missing/mismatched tokens return `403 Forbidden` with a friendly "Session or form token expired, please reload and try again" error.
2. **Same-Origin Header Check:**
   - Verify `Origin` (or `Referer` if `Origin` absent) matches the configured `site.public_url` origin for browser POSTs.

---

## 5. Registration Modes & Built-In Anti-Spam

Controlled by `settings['registration.mode']` (`open` | `approval` | `invite_only` | `closed`):

| Mode | Public `/register` Accessible? | Resulting Initial User State | Notes |
|---|---|---|---|
| `open` | Yes | `active` (or `pending_email` if `registration.require_email_verification = true`) | Open self-service registration |
| `approval` | Yes | `pending_approval` (after optional email verify) | Appears in `/mod/approval`; moderators approve or reject with optional reason |
| `invite_only` | Yes (requires valid invite code) | `active` (or `pending_email` if enabled) | Atomically validates & consumes `invite_codes` row and records `users.invited_by_user_id` |
| `closed` | Returns `403` / closed notice | N/A | Only Admins can create accounts via `/admin/users/new` |

### 5.1 Invite Codes (`invite_codes`)
- Generated by Admins (and optionally trusted groups if `invite.create` permission is granted).
- Stored as `SHA-256(code)` (plus short non-secret prefix `code_hint` for admin display), with `max_uses`, `uses_count`, optional `expires_at`, optional `assign_group_id`, and `created_by`.
- Consumed inside the registration DB transaction using `UPDATE invite_codes SET uses_count = uses_count + 1 WHERE id = $1 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > NOW()) AND (max_uses IS NULL OR uses_count < max_uses) RETURNING id`.

### 5.2 Built-In Lightweight Anti-Spam (No Mandatory External CAPTCHA)
Applied on `open` and `approval` registrations (and configurable for guest/new-user edge paths):
1. **Honeypot field:** Hidden off-screen/ARIA-hidden field (not named `honeypot`) that must remain empty.
2. **Minimum submit timing:** HMAC-signed form render timestamp; submissions arriving faster than `3 seconds` are rejected politely.
3. **Optional Custom Q&A:** Admin-configured question/accepted-answers pairs (compatible with SMF `qanda` concept) evaluated case-insensitively.
4. **IP/Email Ban Check:** Evaluated against `ban_rules` (`register_only` or `full`) before creating the account.

---

## 6. RBAC Architecture & Complete Permission Matrix

### 6.1 Group Model
Boardwright supports four group categories in `groups`:
1. **Built-in `Guests` (`id = -1`, virtual):** Applied exclusively when `CurrentUser == None`.
2. **Built-in `Registered Members` (`id = 0` or reserved system ID):** Implicitly applies to all `active` authenticated users.
3. **Role Groups (`min_posts IS NULL`):**
   - Stock presets: `Administrators` (`is_admin = true`, `is_staff = true`), `Global Moderators` (`is_staff = true`), plus arbitrary admin-created role groups (e.g., `VIP`, `Restricted / Read-Only`).
   - Users have one `users.primary_group_id` (used for primary badge/color display) plus zero or more secondary rows in `user_groups`.
4. **Post-Count Groups (`min_posts IS NOT NULL`):**
   - Automatically computed/synced when `user.post_count` crosses thresholds (for display badges and optional privilege unlocks, matching SMF post-based membergroups).
5. **Board Moderators (`board_moderators` & `board_moderator_groups`):**
   - Assigns specific users or groups as moderators of specific boards (and optionally inherited down sub-boards).

### 6.2 Permission Evaluation Algorithm (Precedence Rules)
Permission evaluation lives strictly in `bw-core` as pure deterministic logic (`PermissionEvaluator::can(...)`) and is enforced identically across web handlers, HTMX partials, search queries, attachments, and plugins:

```text
function has_permission(viewer, perm_key, board_id?):
  1. if settings.allow_guest_access == false AND viewer is None:
       return DENY

  2. if viewer is None:
       return board_or_global_lookup(groups = [GUESTS], perm_key, board_id) == ALLOW

  3. if viewer.status != 'active' OR viewer.has_full_ban:
       return DENY

  4. if viewer.has_admin_group (any assigned group has is_admin == true):
       return ALLOW  // Administrators bypass all board/global denials

  5. if viewer.has_post_only_ban AND perm_key in WRITE_PERMISSIONS:
       return DENY   // Read-only timeout blocks posting/PMs/voting/reporting

  6. effective_groups = {REGISTERED_MEMBERS, viewer.primary_group_id}
                        ∪ viewer.secondary_group_ids
                        ∪ viewer.qualifying_post_count_group_ids

  7. rules = lookup_rules(effective_groups, perm_key, board_id)
     if any rule == DENY:
       return DENY   // Explicit DENY always wins across all non-admin groups

  8. if any rule == ALLOW:
       return ALLOW

  9. if board_id is Some(b) AND viewer.is_board_moderator(b)
        AND perm_key in BOARD_MODERATOR_BUNDLE:
       return ALLOW  // Board-mod bundle grants mod perms unless explicitly DENIED in step 7

  10. return DENY    // Default deny
```

- **Ownership & Time-Window Checks:** Permissions like `post.edit_own`, `post.delete_own`, and `topic.lock_own` additionally require `resource.author_id == viewer.id`, topic not locked (unless `mod.reply_locked`), and `NOW() - resource.created_at <= setting.own_edit_limit` (if configured non-zero). Additionally, `post.reply` on a specific topic is denied if an unexpired row exists in `topic_reply_bans` for `(topic_id, viewer.id)`.
- **Board Visibility Independence:** Each board binds to a `permission_profile_id` (`board_permissions`), and `board.view` is evaluated directly on the target `board_id`. Child boards do not implicitly bypass or inherit a parent board's `DENY`, matching SMF `boards.member_groups` cleanly while navigation omits unreachable branches.

### 6.3 Global Permission Keys

| Permission Key | Description | Default Guest | Default Member | Global Mod | Admin |
|---|---|---|---|---|---|
| `site.view` | Browse forum when public | Allow | Allow | Allow | Allow |
| `search.use` | Access `/search` | Allow | Allow | Allow | Allow |
| `members.view_list` | View `/members` directory | Deny | Allow | Allow | Allow |
| `profiles.view` | View `/users/{id}` profiles | Deny | Allow | Allow | Allow |
| `profile.edit_own` | Edit own profile fields & avatar | — | Allow | Allow | Allow |
| `profile.change_display_name` | Change own `display_name` | — | Allow | Allow | Allow |
| `profile.custom_title` | Set own custom user title | — | Deny | Allow | Allow |
| `profile.signature` | Use/edit signature | — | Allow | Allow | Allow |
| `pm.use` | Read & send Private Messages | — | Allow | Allow | Allow |
| `pm.add_participants` | Add recipients to existing PM threads | — | Allow | Allow | Allow |
| `invite.create` | Generate registration invite codes | — | Deny | Deny | Allow |
| `mod.reports` | View & resolve `/mod/reports` | — | Deny | Allow | Allow |
| `mod.warn` | Issue & view `/mod/warnings` | — | Deny | Allow | Allow |
| `mod.ban` | Manage `/mod/bans` | — | Deny | Allow | Allow |
| `mod.approve_users` | Approve/reject `pending_approval` signups | — | Deny | Allow | Allow |
| `mod.audit_view` | Read `/mod/audit` | — | Deny | Allow | Allow |
| `admin.access` | Access `/admin/*` (normally via `is_admin`) | — | Deny | Deny | Allow |

### 6.4 Board Permission Keys (Scoped to `permission_profiles`)

| Permission Key | Description | Guest | Member | Board Mod Bundle | Global Mod |
|---|---|---|---|---|---|
| `board.view` | See board, topics, posts, search results | Allow* | Allow | Yes | Allow |
| `topic.create` | Start new topics | Deny | Allow | Yes | Allow |
| `topic.create_poll` | Attach a poll when creating a topic | Deny | Allow | Yes | Allow |
| `post.reply` | Reply to unlocked topics | Deny | Allow | Yes | Allow |
| `post.edit_own` | Edit own posts (within optional time limit) | Deny | Allow | Yes | Allow |
| `post.delete_own` | Soft-delete own posts (within optional time limit) | Deny | Allow | Yes | Allow |
| `post.view_revisions` | View edit revision diffs on visible posts | Deny | Deny | Yes | Allow |
| `post.bypass_approval` | Publish immediately in moderated boards | Deny | Allow | Yes | Allow |
| `topic.lock_own` | Lock/unlock own topics | Deny | Deny | Yes | Allow |
| `attachment.view_inline` | View inline thumbnails/images | Allow* | Allow | Yes | Allow |
| `attachment.download` | Download attachment binaries | Deny | Allow | Yes | Allow |
| `attachment.upload` | Upload attachments in composer | Deny | Allow | Yes | Allow |
| `poll.vote` | Vote (and change vote if poll allows) | Deny | Allow | Yes | Allow |
| `post.report` | Report posts to moderators | — | Allow | Yes | Allow |
| `mod.approve_posts` | Approve/unapprove topics & posts | — | Deny | Yes | Allow |
| `mod.edit_any` | Edit any post in board | — | Deny | Yes | Allow |
| `mod.delete_any` | Soft-delete & restore any post/topic in board | — | Deny | Yes | Allow |
| `mod.hard_purge` | Permanently purge soft-deleted items | — | Deny | Deny | Deny (Admin) |
| `mod.lock_any` | Lock/unlock any topic | — | Deny | Yes | Allow |
| `mod.sticky` | Sticky/unsticky topics | — | Deny | Yes | Allow |
| `mod.move` | Move topics out of/into board | — | Deny | Yes | Allow |
| `mod.split_merge` | Split posts to new topic / merge topics | — | Deny | Yes | Allow |
| `mod.reply_ban` | Issue/revoke thread-level reply bans on topics in board | — | Deny | Yes | Allow |
| `mod.reply_locked` | Reply to locked topics | — | Deny | Yes | Allow |
| `mod.view_ips` | View `posts.ip_addr` on posts | — | Deny | Yes | Allow |

*\*Note: Overridden to `DENY` globally whenever `allow_guest_access = false`.*

---

## 7. Private-Forum Isolation (`allow_guest_access = false`)

When `settings['site.allow_guest_access'] = false`, Boardwright enforces **three-layer defense-in-depth**:

1. **Axum `PrivateForumGuard` Middleware (Outer Layer):**
   - Runs before route handlers and before legacy SMF redirect resolution.
   - Permits unauthenticated requests **only** to an explicit allowlist:
     - `/login`, `/2fa`, `/register` (when mode != `closed`), `/verify-email`, `/password-reset`, `/password-reset/confirm`
     - `/assets/*`, `/themes/*/assets/*`
     - `/healthz`, `/readyz`
   - All other paths return:
     - `302 Found` → `{base_path}/login?next={percent_encoded_relative_url}` for browser navigation (`GET`/`HEAD`).
     - `401 Unauthorized` (with `HX-Redirect: {base_path}/login` when `HX-Request: true`) for non-GET or asset/attachment/API calls.
2. **Domain Evaluator Refusal (`bw-core`):**
   - `PermissionEvaluator` unconditionally returns `DENY` for `viewer == None` when `allow_guest_access = false`—even if a route handler or plugin forgets to check middleware.
3. **Cache & Header Isolation:**
   - All authenticated HTML, attachment (`/attachments/{id}`), and avatar responses set `Cache-Control: private, no-store` (or `private, max-age=3600, must-revalidate` for immutable content-hashed attachments) and `Vary: Cookie` so reverse proxies/CDNs never cache private forum data for anonymous visitors.
   - Set `Referrer-Policy: no-referrer` (or `same-origin`) in private mode and `<meta name="robots" content="noindex, nofollow">`.
4. **Safe `next` Redirect Validation:**
   - On login completion, `next` is accepted **only** if it begins with `{base_path}/` (or `/` when `base_path == ""`), does **not** begin with `//` or `/\`, contains no scheme (`http:`, `javascript:`), and has no CR/LF characters. Otherwise, redirect to `{base_path}/`.
5. **Private RSS/Atom Feed Tokens:**
   - Feed endpoints (`/feed`, `/boards/{id}/feed`, `/topics/{id}/feed`) accept a revocable per-user token (`?token={feed_token}` or `Authorization: Bearer {feed_token}`) verified against `SHA-256` digests in `user_feed_tokens`.
   - Feed tokens grant **read-only RSS/Atom access strictly scoped to that user's `board.view` permissions**, immediately reject `deactivated` or `full`-banned users, never create a web session, never elevate privileges, and always respond with `Cache-Control: private, no-store`.

---

## 8. Bans, Rate Limiting & HTTP Security Headers

### 8.1 Bans (`bans` + `ban_rules`)
- **Ban Scopes (`bans.scope`):**
  - `full`: Blocks login, invalidates existing sessions, blocks guest access from matching IP.
  - `post_only`: User can still log in and read allowed boards, but `WRITE_PERMISSIONS` (topics, replies, edits, PMs, polls, reports) are denied with a clear ban expiry notice.
  - `register_only`: Blocks new registrations matching `email_pattern` or `ip_cidr`.
- **Rule Types (`ban_rules.rule_type`):**
  - `user_id` (exact integer ID)
  - `email_pattern` (case-insensitive pattern / wildcard domain match)
  - `ip_cidr` (`INET` / `CIDR` supporting both IPv4 and IPv6 ranges via PostgreSQL `>>=` containment)
- **Reason Split:** `bans.reason` is shown to the banned user; `bans.staff_notes` is strictly visible to moderators/admins only.

### 8.2 Cloudflare, WAF Proxy Resolution & Anti-Login-Hammering

#### Cloudflare / WAF & Reverse Proxy Contract
- **Explicit Trusted Proxies (`network.trusted_proxies`):** Allowlist of IPv4/IPv6 CIDRs (e.g., local nginx/Caddy `127.0.0.1/32`, container subnet, or Cloudflare/WAF edge CIDR ranges maintained by the operator via config/file or explicit CLI update—never phoned-home silently at runtime).
- **Client IP Extraction (`network.client_ip_header`):** Supports `"peer"` (default—ignores forwarding headers), `"x-forwarded-for"` (walks right-to-left skipping trusted proxy CIDRs), `"cf-connecting-ip"`, `"true-client-ip"`, or a custom WAF header name.
  - **Strict Origin Spoof Guard:** Forwarding headers are **unconditionally ignored** unless the direct TCP peer IP belongs to `network.trusted_proxies`. If an attacker hits the origin IP/port directly with a forged `CF-Connecting-IP` or `X-Forwarded-For` header, Boardwright sees the attacker's real TCP peer IP.
- **Authoritative `site.public_url` (No Host-Header Poisoning):** Canonical URLs, password-reset email links, CSRF `Origin` checks, and `Secure` cookie flags derive strictly from configured `site.public_url`, never from untrusted `Host` or `X-Forwarded-Host` request headers.
- **WAF / Edge Cache Hygiene:** Every authenticated response (and all routes when `allow_guest_access = false`) emits `Cache-Control: private, no-store` and `Vary: Cookie` so Cloudflare/CDN edge cache rules can never cache one member's session HTML or CSRF token for another visitor.

#### Three-Layer Anti-Login-Hammering & Resource Exhaustion Defenses
1. **Layer A — Per-IP Rate Limit:** Token bucket (`10` failed attempts / `15 min` per resolved client IP) returns `429 Too Many Requests` with `Retry-After` before touching password hashing.
2. **Layer B — Per-`(IP, Account)` Escalating Cooldown (`auth_lockouts`):** Persisted in PostgreSQL (`scope_key = "ip_acct:{ip}:{lower_identifier}"`) so lockouts survive restarts and protect across replicas without locking out the legitimate account owner from their own IP:
   - `5` failures → `60s` cooldown
   - `8` failures → `5m` cooldown
   - `12` failures → `15m` cooldown
   - `16+` failures → `1h` cap cooldown
   - Cleared automatically on successful login for that `(IP, Account)` pair.
3. **Layer C — Global Distributed Spray Guard (`auth_lockouts`):** Tracks distinct-IP failed attempts per `LOWER(identifier)` (`scope_key = "acct:{lower_identifier}"`) over a rolling `15 min` window. At `>= 15` distributed failures, triggers a temporary `15 min` password-login cooldown (never a permanent lockout, preventing griefing), emits a `security.login_spray` structured log + optional Wave 3 admin audit/webhook alert, while still allowing verified password-reset recovery.
4. **Argon2id / bcrypt CPU & Memory Exhaustion Guard:** Wrap password hashing/verification in a bounded `tokio::sync::Semaphore` (`max_concurrent_hashes = max(2, num_cpus)`, configurable) with a short wait timeout (`2s` → `503 Service Unavailable` + `Retry-After`). Cheap Layer A/B/C checks run *before* acquiring the semaphore so login floods cannot OOM or peg CPU.
5. **Fail2ban / CrowdSec / WAF Structured Logs:** Every failed login, 2FA failure, and lockout emits a structured JSON log event (`event = "auth.login_failed" | "auth.lockout_triggered"`, `client_ip`, `lockout_scope`, `reason` — never logging raw passwords, TOTP codes, or session tokens) for zero-effort Fail2ban, CrowdSec, or WAF ingestion.

#### Endpoint Rate-Limit Buckets (Configurable Defaults)

| Endpoint / Action | Limit (Defaults, Configurable) | Key |
|---|---|---|
| `POST /login` | `10` failed attempts / `15 min` per IP + Layer B `(IP, Account)` & Layer C Distributed Spray lockouts | Client IP & `LOWER(identifier)` |
| `POST /2fa` | `5` attempts per pending challenge token + `15 / 15 min` per IP | Pending token & IP |
| `POST /register` | `5` attempts / `1 hour` per IP | Client IP |
| `POST /password-reset` | `5` requests / `1 hour` per IP & `3 / 1 hour` per email | Client IP & email |
| Topic / Post / PM creation | Configurable flood cooldown (default `15s` between posts; `30` posts / `10 min` burst) | `user_id` |
| `GET /search` | `30` searches / `1 min` | `user_id` or Client IP |

### 8.3 HTTP Security Headers & Uploaded Asset Defense
- **`Content-Security-Policy`:**
  - `default-src 'self'`
  - `script-src 'self' 'nonce-{per_request_nonce}'` (used strictly for the tiny anti-FOUC theme/scheme `<head>` snippet; when `storage.static_cdn_url` is explicitly configured by the operator, its origin is appended)
  - `style-src 'self' 'unsafe-inline'` (minimal inline style allowance for sanitized color/layout attributes; `storage.static_cdn_url` origin appended when configured)
  - `font-src 'self'` (`storage.static_cdn_url` origin appended when configured)
  - `img-src 'self' data: https:` (plus configured `storage.static_cdn_url` / `storage.media_cdn_url` origins; or restricted further when external-image policy disables external `<img>`)
  - `frame-src` strictly allowlisted to configured `bw-embeds` provider origins (e.g., `https://www.youtube-nocookie.com`)
  - `frame-ancestors 'none'`; `base-uri 'self'`; `form-action 'self'`
- **Standard Hardening Headers:**
  - `X-Content-Type-Options: nosniff`
  - `X-Frame-Options: DENY`
  - `Referrer-Policy: strict-origin-when-cross-origin` (public mode) or `no-referrer` (private mode)
  - `Strict-Transport-Security: max-age=31536000; includeSubDomains` (when served over HTTPS)
- **Uploaded SVG / Active Content XSS Defense:**
  - User-uploaded attachments or avatars with SVG, HTML, XML, or scriptable types (`image/svg+xml`, `text/html`, `application/xhtml+xml`, `application/xml`) are **never** rendered inline on the application origin:
    - Avatars reject SVG entirely at upload (raster `PNG`, `JPEG`, `WebP`, `GIF` only, re-encoded/validated).
    - Attachments with non-safe-raster MIME types are always served with `Content-Disposition: attachment; filename="..."`, `X-Content-Type-Options: nosniff`, and `Content-Security-Policy: default-src 'none'; sandbox`.
