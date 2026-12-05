# 06 — SMF 2.0 / 2.1 Audit & Migration Specification

This specification defines the **Wave 0** `boardwright audit smf` CLI contract and the **Wave 1–3** `boardwright import smf` migration engine (`bw-import` + `bw-import-smf`), including SMF 2.0 vs. 2.1 schema handling, column-level mappings, attachment resolution, PM privacy splitting, dry-run/parity verification, and incremental delta cutover.

---

## 1. Two-Layer Importer Architecture (`bw-import` + `bw-import-smf`)

1. **`bw-import` (Source-Agnostic Engine):**
   - Defines canonical Intermediate Representation (IR) structs (`ImportCategory`, `ImportGroup`, `ImportUser`, `ImportBoard`, `ImportTopic`, `ImportPost`, `ImportAttachment`, `ImportPoll`, `ImportPmConversation`, `ImportBan`, `ImportReadState`, `ImportAuditEvent`).
   - Owns PostgreSQL bulk loading (batched inserts / `COPY` streams), ID reservation, sequence resets (`setval`), `BlobStore` attachment hashing & sharded storage, dry-run diff summaries, and post-import parity checks.
2. **`bw-import-smf` (Clean-Room SMF Source Adapter):**
   - Connects strictly **read-only** to a source MySQL/MariaDB database (`SET SESSION TRANSACTION READ ONLY`) plus local SMF attachment/avatar directories.
   - Automatically detects SMF 2.0 vs. 2.1 schema differences via `{prefix}settings` and `information_schema` introspection.
   - Streams rows in bounded primary-key cursor chunks (`LIMIT 5000`) to maintain constant memory on multi-hundred-thousand-post forums.

---

## 2. Wave 0 Deliverable: `boardwright audit smf` CLI Specification

`boardwright audit smf` ships in **Wave 0** so admins can inspect database health, password hash mix, attachment files, third-party mod tables, and BBCode corpus behavior **before** migrating or running the web server.

### 2.1 CLI Invocation, Flags & Exit Codes

```text
boardwright audit smf [OPTIONS]

Options:
  --mysql-url <DSN>            MySQL/MariaDB connection string (or env BW_SMF_MYSQL_URL)
  --prefix <PREFIX>            Table prefix [default: smf_] (validated: ^[A-Za-z0-9_]+$)
  --attachments-dir <SPEC>     Override attachment folder(s): <PATH> or <folder_id>=<PATH> (repeatable)
  --output-md <FILE>           Write Markdown audit report to FILE (or '-' for stdout)
  --output-json <FILE>         Write machine-readable JSON report to FILE
  --bbcode-workers <N>         Worker threads for streaming BBCode corpus check [default: num_cpus]
  --fail-on-missing-attach     Return exit code 2 if missing attachment files exceed 0 (optional)
```

- **Strict Identifier Safety:** `--prefix` is validated strictly against `^[A-Za-z0-9_]+$` before constructing table names; all data predicates use parameterized `sqlx` queries.
- **Credential Redaction:** `--mysql-url` / `BW_SMF_MYSQL_URL` passwords are masked (`mysql://user:***@host/db`) in terminal logs and never written to `--output-md` or `--output-json`.
- **Privacy Guarantee:** Audit reports emit **counts, histograms, table names, and non-PII structural diagnostics only**—never member usernames, emails, IP addresses, password hashes, or raw post bodies.
- **Exit Codes:**
  - `0` — Audit completed cleanly (may include non-blocking warnings in report).
  - `2` — Blocking readiness failure (cannot connect to MySQL, missing required stock SMF tables, unsupported schema, or `--fail-on-missing-attach` triggered).
  - `3` — Invalid CLI flags or unreadable `--attachments-dir` path.

### 2.2 Read-Only Audit Checks Performed

1. **Version, Charset & Core Settings Detection:**
   - Queries `{prefix}settings` (`smfVersion`, `mbname`, `allow_guestAccess`, `attachmentUploadDir`, `recycle_enable`, `recycle_board`, `currentAttachmentUploadDir`).
   - Detects SMF `2.0.x` vs. `2.1.x` from `smfVersion` and table existence (`board_permissions_view`, `user_alerts`, `user_drafts`, `smiley_files`).
   - Inspects `information_schema.TABLES` and `COLUMNS` for table charsets/collations (`latin1`, `utf8` / `utf8mb3`, `utf8mb4`).
2. **Complete Table Inventory & Third-Party Mod Classification:**
   - Lists all tables in the target schema and classifies `{prefix}*` tables into:
     - `wave1_core` (13 tables)
     - `wave2_interactive` (30 tables)
     - `optional_plugin` (6 tables)
     - `skipped_ephemeral` (24 tables)
     - **`unmapped_third_party`**: Any non-stock tables (with exact row counts and schema sizes) so admins see every mod table upfront.
3. **Scale & Referential Health Metrics:**
   - Exact row counts for categories, boards, topics, posts, members, membergroups, attachments, polls, personal messages, bans, and warnings/reports.
   - Oldest and newest `messages.poster_time` timestamps.
   - **Data Integrity & Collision Checks:**
     - Orphan posts (`messages` whose `id_topic` or `id_board` does not exist).
     - Orphan topics (`topics` missing `id_first_msg` or `id_last_msg`).
     - Guest/deleted-author posts (`messages.id_member = 0` or missing from `members`).
     - **Case-Insensitive Uniqueness Collisions:** Counts duplicate `LOWER(member_name)` or `LOWER(email_address)` rows in `members` (excluding empty emails if any) that would violate Boardwright's `uq_users_username_ci` / `uq_users_email_ci` unique indexes so collision resolution can be planned before import.
4. **Password Hash Audit:**
   - Streams `members.passwd` (never printing values) and categorizes into counts:
     - `smf_bcrypt` (`$2y$`, `$2b$`, or `$2a$`, length 60)
     - `smf_sha1` (40 lowercase/uppercase hex characters)
     - `empty_or_disabled` (empty string or placeholder)
     - `unknown_format` (e.g., older SMF 1.x MD5/custom hash requiring password reset on cutover)
   - Counts SMF 2.1 accounts with `tfa_secret != ''`.
5. **Attachment Disk Integrity Audit:**
   - Parses `settings.attachmentUploadDir` supporting plain path strings (SMF 2.0), PHP serialized folder maps (`a:N:{i:1;s:...}`), and JSON folder maps (`{"1":"..."}`, SMF 2.1), applying any `--attachments-dir` CLI overrides.
   - Streams `{prefix}attachments` (`id_attach`, `id_thumb`, `id_folder`, `attachment_type`, `filename`, `file_hash`, `size`):
     - Resolves disk path candidate order: `{dir}/{id_attach}_{file_hash}` (with optional `.dat` fallback if configured), or legacy unhashed `{dir}/{id_attach}_{sanitized_filename}` when `file_hash == ''`.
     - Verifies file existence and compares disk byte size against `attachments.size`.
     - Reports counts and bytes for: `total_rows`, `normal_attachments`, `avatars`, `thumbnails`, `present_ok`, `size_mismatch`, `missing_files`, and `total_disk_bytes`.
6. **Streaming `bw-bbcode` Corpus Audit:**
   - Streams `{prefix}messages` in primary-key chunks (`WHERE id_msg > $last_id ORDER BY id_msg ASC LIMIT 5000`) through `bw-bbcode::parse_with_diagnostics` across worker threads.
   - Emits:
     - `posts_scanned` and throughput (`posts_per_second`)
     - `panics_count` (must be `0` — Wave 0 exit gate)
     - `recognized_tag_histogram` (sorted frequency map)
     - **`unknown_tags_histogram`** (every unrecognized `[tag]` seen across the entire corpus)
     - `malformed_nesting_count` (unclosed/crossed/orphan tags)
     - `html_br_posts`, `html_entity_posts`, `http_external_img_count`, `attach_tag_count`.

### 2.3 Canonical JSON Report Schema (`schema_version = 1`)

```json
{
  "schema_version": 1,
  "generated_at_utc": "2026-12-05T12:00:00Z",
  "source": {
    "smf_version": "2.1.x",
    "detected_generation": "smf_2_1",
    "table_prefix": "smf_",
    "database_charset": "utf8mb4",
    "allow_guest_access": false
  },
  "tables": {
    "wave1_core": [ { "name": "smf_messages", "rows": 400000 } ],
    "wave2_interactive": [],
    "optional_plugin": [],
    "skipped_ephemeral": [],
    "unmapped_third_party": [ { "name": "smf_custom_mod", "rows": 1200 } ]
  },
  "health": {
    "counts": {
      "members": 950,
      "categories": 5,
      "boards": 30,
      "topics": 22000,
      "posts": 400000,
      "polls": 180,
      "personal_messages": 14000,
      "attachments": 18500,
      "ban_groups": 12
    },
    "oldest_post_utc": "2012-03-01T00:00:00Z",
    "newest_post_utc": "2026-11-30T00:00:00Z",
    "orphan_posts": 0,
    "orphan_topics": 0,
    "guest_or_missing_author_posts": 42,
    "duplicate_username_ci": 0,
    "duplicate_email_ci": 1
  },
  "passwords": {
    "smf_bcrypt": 890,
    "smf_sha1": 58,
    "empty_or_disabled": 2,
    "unknown_format": 0,
    "tfa_enabled_members": 45
  },
  "attachments": {
    "folders_resolved": 1,
    "present_ok": 18495,
    "size_mismatch": 0,
    "missing_files": 5,
    "total_disk_bytes": 4829104128
  },
  "bbcode_corpus": {
    "posts_scanned": 400000,
    "duration_ms": 2150,
    "panics_count": 0,
    "malformed_nesting_count": 1420,
    "html_br_posts": 398100,
    "html_entity_posts": 210400,
    "http_external_img_count": 640,
    "attach_tag_count": 3100,
    "recognized_tags": { "quote": 145000, "url": 62000, "b": 41000 },
    "unknown_tags": { "youtube": 320, "customtag": 14 }
  },
  "blocking_issues": [],
  "warnings": [ "5 missing attachment files on disk", "1 duplicate case-insensitive email" ]
}
```

---

## 3. SMF 2.0 vs. SMF 2.1 Schema Differences Matrix

| Feature / Table | SMF 2.0 | SMF 2.1 | `bw-import-smf` Handling |
|---|---|---|---|
| **Password Hashes** | `members.passwd` (`CHAR(40)` SHA-1) | `members.passwd` (`$2y$` bcrypt + legacy SHA-1) | Classify per-row via prefix/length into `smf_bcrypt` \| `smf_sha1` \| `disabled` |
| **IP Columns** | `VARCHAR` IPv4/IPv6 text (`poster_ip`, `member_ip`) | `VARBINARY(16)` binary packed IPv4 (4B) / IPv6 (16B) | Detect column `DATA_TYPE`; parse ASCII or unpack 4/16-byte network order into PostgreSQL `INET` |
| **Ban IP Ranges** | `ban_items.ip_low1..4` & `ip_high1..4` (octets) | `ban_items.ip_low` & `ip_high` (`VARBINARY(16)`) | Convert `[ip_low, ip_high]` interval into minimal covering CIDR list (`ban_rules.ip_cidr`) |
| **Attachment Folders** | Plain string or PHP serialized array (`attachmentUploadDir`) | JSON object (`{"1": "/path"}`) or PHP serialized array | Parse all 3 formats cleanly; apply `--attachments-dir` path overrides |
| **Board View Access** | `boards.member_groups` + `deny_member_groups` CSV only | Same CSVs + `board_permissions_view` table | Synthesize `board.view` `allow`/`deny` rows from whichever schema source is authoritative |
| **Smileys** | `smileys.filename` directly on `smileys` | Normalized `smileys` + `smiley_files(id_smiley, smiley_set, filename)` | Join `smiley_files` on default `smiley_set` when present; read `smileys.filename` in 2.0 |
| **2FA, Alerts, Drafts** | Not in stock core | `members.tfa_secret`, `membergroups.tfa_required`, `user_alerts`, `mentions`, `user_drafts` | Import when tables/columns exist; default cleanly when absent in 2.0 |
| **Charset & Entities** | Often `latin1` / `utf8mb3` + HTML entities in `subject`/`body` | `utf8mb3` / `utf8mb4` + HTML entities | Decode MySQL strings as UTF-8; entity-decode `subject`, `topics.title`, `boards.name`; keep `body_raw` with `body_format = 'smf_bbcode'` |

---

## 4. Wave 1 Column-Level Mapping Specification (Archive Import)

All Wave 1 imports seed Boardwright's built-in system rows first: `Guests` (`id = -1`), `Registered Members` (`id = 0` or reserved), and default `permission_profiles` (`id = 1`).

### 4.1 `categories` → `categories`
- `id_cat` → `id`
- `name` (entity-decoded) → `name`, generated `slug`
- `cat_order` → `sort_order`

### 4.2 `membergroups` → `groups`
- `id_group` → `id` (keep IDs `1` = Administrators, `2` = Global Moderators, `3` = Moderator, `4+` custom/post groups cleanly mapped)
- `group_name` → `name`, `description` → `description`, `online_color` → `badge_color`
- `min_posts`: SMF `-1` (role group) → `NULL`; `>= 0` → `min_posts`
- `id_group = 1` → `is_admin = TRUE, is_staff = TRUE`; `id_group = 2` → `is_staff = TRUE`
- `tfa_required = 1` (SMF 2.1) → `require_2fa = TRUE`

### 4.3 `members` → `users` + `user_groups`
- `id_member` → `id`, `member_name` → `username`, `real_name` (entity-decoded, fallback to `member_name` if empty) → `display_name`
- `email_address` → `email`
  - **Duplicate CI Collision Policy:** If two legacy accounts share `LOWER(member_name)` or `LOWER(email_address)`, keep the higher-post-count/more-recently-active account verbatim and suffix the colliding duplicate deterministically (`username__dup_{id}` / `dup_{id}+{email}`), logging every collision to the import report and `legacy_id_map`.
- `is_activated` mapping:
  - `1` (or `11`? wait — in SMF `>= 10` means banned + `mod 10` activation status!): `status = 'active'` when `(is_activated % 10) == 1`; `0` → `'pending_email'`; `3` | `4` | `5` → `'pending_approval'`; `is_activated >= 10` flags active ban lookup in Wave 2.
- `id_group`: SMF `0` (regular member) → Boardwright `Registered Members` group ID; non-zero → `primary_group_id`.
- `additional_groups` (comma-separated IDs) → rows in `user_groups` (ignoring invalid/missing IDs).
- `passwd` → `password_hash`, `password_scheme` (`smf_bcrypt` | `smf_sha1` | `disabled`).
- `date_registered` (Unix epoch) → `created_at`; `last_login` (`0` → `NULL`) → `last_login_at`.
- `signature` → `signature_raw` (`signature_format = 'smf_bbcode'`), `usertitle` → `custom_title`, `posts` → `post_count`.
- `avatar`: external `http(s)://...` URL → `avatar_url`; local gallery path → copied/resolved cleanly; uploaded attachment avatar (`attachments.attachment_type = 1`) linked via `avatar_attachment_id`.
- `read_cutoff_post_id` → `0` (preserves historical Wave 2 per-board/per-topic cutoffs).

### 4.4 `boards` → `boards`
- `id_board` → `id`, `id_cat` → `category_id`, `id_parent` (`0` → `NULL`) → `parent_board_id`
- `id_profile` → `permission_profile_id`
- `name` (entity-decoded) → `name`, generated `slug`, `description` → `description`, `board_order` → `sort_order`
- **CRITICAL SMF Boolean Inversion (`count_posts`):**
  - In SMF, `boards.count_posts = 0` means **"posts count toward member post count"**, and `1` means **"do NOT count posts"**!
  - Mapping: `boardwright.boards.count_posts = (smf_boards.count_posts == 0)`.
- `redirect` (`''` → `NULL`) → `redirect_url`
- `id_board == recycle_board` (when `recycle_enable = 1`) → `is_recycle_bin = TRUE`
- Topological sort or two-pass insert (`parent_board_id` set in pass 2) avoids parent-before-child FK ordering errors.

### 4.5 `polls` & `poll_choices` → `polls` & `poll_choices`
- `polls`: `id_poll` → `id`, `question` (entity-decoded) → `question`, `id_member` (`0` → `NULL`) → `author_id`, `max_votes`, `change_vote != 0`, `hide_results` (`0` → `'always_visible'`, `1` → `'after_vote'`, `2` → `'after_expiry'`) → `hide_results_mode`, `guest_vote != 0`, `voting_locked != 0` → `is_locked`, `expire_time` (`0` → `NULL`) → `expires_at`.
- `poll_choices`: SMF uses composite `(id_poll, id_choice)` where `id_choice` starts at `0` per poll; Boardwright assigns `poll_choices.id` and retains an in-memory/map lookup `(id_poll, id_choice) -> poll_choices.id` for Wave 2 `log_polls` import.

### 4.6 `topics` & `messages` → `topics` & `posts`
- **Topic Redirect Stubs (`topics.id_redirect_topic > 0`):** Do not create fake empty discussions; record `(source_kind = 'merged_topic', legacy_id = id_topic, target_id = id_redirect_topic)` in `legacy_id_map` so old links redirect `301` cleanly!
- `topics`: `id_topic` → `id`, `id_board` → `board_id`, `id_member_started` (`0` → `NULL`) → `author_id`, `is_sticky != 0`, `locked != 0` → `is_locked`, `approved = 1` → `is_approved`, `num_views` → `view_count`, `num_replies` → `reply_count`, `id_poll` (`0` → `NULL`) → `poll_id`, `id_first_msg` → `first_post_id`, `id_last_msg` → `last_post_id`. Topic `title` and `created_at` come from its opening post (`id_first_msg`).
- `posts`: `id_msg` → `id`, `id_topic` → `topic_id`, `id_board` → `board_id`, `id_member` (`0` → `NULL`) → `author_id`, `poster_name` → `author_name_snapshot`, `subject` (entity-decoded) → `subject`, `body` → **`body_raw` verbatim** with `body_format = 'smf_bbcode'`, `approved = 1` → `is_approved`, `modified_time` (`0` → `NULL`) → `edited_at`, `modified_reason` → `edit_reason`, `poster_ip` → `ip_addr`, `poster_time` → `created_at`.
- **Render & Index Pass:** Parallel worker pool computes `body_html_cache` (via `bw-bbcode` + `ammonia`) and `body_plain` → `search_tsv` during bulk load so the Wave 1 archive launches immediately searchable and cached.

### 4.7 `attachments` → `attachments` + `BlobStore`
- **`attachment_type = 0` (post attachments):** Copy original file bytes verbatim (without re-encoding) into sharded `LocalBlobStore`, compute `sha256`, link `post_id = id_msg` (`0` → skip or orphan log). If `id_thumb > 0`, locate the `attachment_type = 3` thumbnail row, store thumbnail bytes under `thumbnail_key`, and do **not** emit a separate attachment row for the thumbnail.
- **`attachment_type = 1` (avatars):** Store into `BlobStore` under avatar key, insert row with `is_avatar = TRUE, post_id = NULL`, and set `users.avatar_attachment_id`.

---

## 5. Wave 2 Column-Level Mapping Specification (Interactive, PMs, Read State & Mod)

### 5.1 Permissions & Moderators
- `permission_profiles` → `permission_profiles`
- `permissions` → `global_permissions`, mapping SMF permission names (`view_members` → `members.view_list`, `search_posts` → `search.use`, `pm_read`/`pm_send` → `pm.use`, etc.) and `add_deny` (`1` → `'allow'`, `0` → `'deny'`).
- `board_permissions` + `board_permissions_view` + `boards.member_groups` / `deny_member_groups` → `board_permissions`:
  - Map SMF board permissions (`post_new` → `topic.create`, `post_reply_any`/`own` → `post.reply`, `modify_own` → `post.edit_own`, `delete_own` → `post.delete_own`, `poll_vote` → `poll.vote`, `view_attachments` → `attachment.download`, `report_any` → `post.report`, `moderate_board` → board mod bundle, etc.).
  - Translate `board_permissions_view` (SMF 2.1) or `boards.member_groups` / `deny_member_groups` (SMF 2.0) into `board.view` (`allow` / `deny`) rows per profile/board (creating distinct `permission_profiles` automatically when two boards share an SMF profile ID in name but differ in `member_groups` visibility!).
- `moderators` → `board_moderators`; `moderator_groups` → `board_moderator_groups`.

### 5.2 Private Messages (Strict BCC & Participant-Change Splitting)
In SMF, `personal_messages` groups replies via `id_pm_head`, while `pm_recipients` stores `(id_pm, id_member, bcc, is_read, deleted)`. Recipients can change mid-thread or be `bcc = 1`.
- **Zero-Leakage Grouping Algorithm:**
  1. For each `id_pm`, compute the sorted non-BCC participant set: `S = sorted({ id_member_from } ∪ { r.id_member | r.bcc == 0 })`.
  2. Group non-BCC messages into `pm_conversations` keyed by `(id_pm_head, S)`. Whenever a reply adds or removes recipients, it cleanly starts a separate conversation so historical messages are never exposed to unaddressed users and excluded users cannot see later replies.
  3. For any recipient with `bcc = 1` on `id_pm`, deliver an isolated single-message conversation `(sender, bcc_recipient)` so BCC anonymity is 100% preserved.
  4. Map `pm_participants.last_read_pm_id` from `MAX(id_pm)` where `is_read = 1`, `is_deleted` from `pm_recipients.deleted`, and `pm_labels` / `pm_labeled_messages` → `pm_labels` / `pm_conversation_labels`.

### 5.3 Bans, Read State, Polls, Drafts, Custom Fields & Audit
- **Bans (`ban_groups` + `ban_items`):** Map `cannot_access` / `cannot_login` → `'full'`, `cannot_post` → `'post_only'`, `cannot_register` → `'register_only'`. Convert `[ip_low, ip_high]` intervals (IPv4 or IPv6) into minimal covering CIDR blocks (`ban_rules.ip_cidr`); map `id_member > 0` → `user_id`; map `email_address != ''` → `email_pattern`.
- **Read State:**
  - `log_topics` → `topic_read_state` (`last_read_post_id = id_msg`, `is_unwatched = (unwatched != 0)`).
  - `log_boards` + `log_mark_read` → `board_read_state` (`mark_read_cutoff_post_id = GREATEST(log_boards.id_msg, log_mark_read.id_msg)`).
  - `log_notify` → `board_subscriptions` / `topic_subscriptions`.
- **Poll Votes:** `log_polls` → `poll_votes` (resolving `(id_poll, id_choice)` through the Wave 1 choice ID map; ignore `id_member = 0` guest rows cleanly).
- **2FA (`members.tfa_secret`):** Optionally decode SMF Base32 secret, re-encrypt with Boardwright's AEAD `security.totp_encryption_key` into `user_totp` (or prompt re-enrollment if configured).
- **Custom Fields:** `custom_fields` → `custom_profile_fields`; `themes` rows where `id_theme = 1` and `variable` matches custom field `col_name` → `user_custom_field_values`.
- **Moderation & Drafts:** `user_drafts` → `user_drafts`; `log_reported` + `log_reported_comments` → `reports` + `report_comments`; `log_actions` → `audit_log`; `approval_queue` verified against `is_approved = FALSE`.

---

## 6. Dry-Run, Parity Verification & Wave 3 Delta Cutover

### 6.1 `--dry-run` Mode
`boardwright import smf --dry-run` executes full source reading, schema validation, unique-index collision resolution, attachment file verification, and BBCode test rendering inside a rolled-back/read-only plan pass—printing exact `to_insert`, `collisions`, `skipped`, and `missing_attachments` counts without modifying PostgreSQL or `BlobStore`.

### 6.2 Post-Import Parity Verifier (`boardwright import verify`)
Runs automatically at the end of every import (and callable standalone):
1. **Row Count Parity:** Compares source vs. PostgreSQL counts for categories, boards, users, topics (excluding redirect stubs), posts, attachments (excluding type-3 thumbnails), polls, poll choices, and PM messages.
2. **Sequence Integrity:** Verifies `pg_get_serial_sequence(...) >= MAX(id)` on every `GENERATED BY DEFAULT` table so subsequent live posts never hit PK collisions.
3. **Counter & Pointer Consistency:** Checks `topics.first_post_id`, `topics.last_post_id`, `topics.reply_count`, `boards.topic_count`, `boards.post_count`, and `boards.last_post_id` match ground-truth `posts` rows.
4. **BlobStore Integrity:** Verifies sampled/all imported attachment blobs exist on disk and match recorded `size_bytes` and `sha256`.
5. **Render & FTS Sanity:** Verifies zero posts have `render_version = 0` or `search_tsv IS NULL` (excluding intentional empty bodies).

### 6.3 Wave 3 Incremental Delta Cutover (`boardwright import smf --delta`)
Enables low-downtime production migration:
1. **Initial Staging Import (`T0`):** Perform full Wave 1+2 import on a copy or live read-only replica. Store high-water marks in `settings['import.smf_watermark']` (`max_user_id`, `max_topic_id`, `max_post_id`, `max_attach_id`, `max_pm_id`, `max_edited_at`).
2. **Maintenance Window (`T1`):** Put the legacy SMF site in read-only maintenance mode.
3. **Delta Pass (`--delta`):**
   - Imports new users (`id_member > max_user_id`), new topics (`id_topic > max_topic_id`), new posts (`id_msg > max_post_id`), posts edited since `T0` (`modified_time >= max_edited_at`), new attachments, new PMs, new poll votes, and refreshed `log_topics` / `log_boards` / `log_mark_read` (`GREATEST` upsert!).
   - Re-runs `recalculate_counters`, sequence sync, and Parity Verifier.
4. **Cutover:** Switch reverse-proxy / Cloudflare origin to Boardwright (`legacy_base_paths` + SMF redirect middleware keep all historical URLs working immediately).
