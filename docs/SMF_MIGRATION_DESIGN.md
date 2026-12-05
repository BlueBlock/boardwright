# Boardwright — SMF Migration Design

Migration from **SMF (Simple Machines Forum) 2.0 and 2.1** is Boardwright's primary adoption wedge. Many communities remain on SMF 2.0 (now EOL) or SMF 2.1 because multi-hop upgrades or messy manual migrations are risky. Boardwright aims to make migrating from either version **auditable, repeatable, dry-runnable, and verifiable**.

---

## 1. Two-Layer Importer Architecture (`bw-import` + `bw-import-smf`)

To keep the core import logic clean and allow future `phpBB` / `MyBB` adapters without rewriting database insertion code:

1. **`bw-import` (Generic Engine):**
   - Defines canonical Intermediate Representation (IR) structs (`ImportUser`, `ImportGroup`, `ImportBoard`, `ImportTopic`, `ImportPost`, `ImportAttachment`, `ImportPm`, `ImportPoll`, `ImportBan`, `ImportReadState`).
   - Owns PostgreSQL bulk loading (`COPY` / batched inserts), ID reservation, sequence resets, attachment hashing/copying, dry-run diff summaries, and post-import parity checks.
2. **`bw-import-smf` (SMF Source Adapter):**
   - Connects read-only to an SMF MySQL/MariaDB database (or reads a staging DB loaded from a dump) + SMF attachment/avatar directories.
   - Detects SMF 2.0 vs. SMF 2.1 schema differences automatically and streams rows into `bw-import` IR.

---

## 2. Supporting SMF 2.0 and SMF 2.1 Together

Key schema differences handled by `bw-import-smf` (detected via `{prefix}settings.smfVersion` and table/column introspection):

| Area | SMF 2.0 | SMF 2.1 | Importer Handling |
|---|---|---|---|
| **Password Hashes** | Primarily `sha1(strtolower(member_name) . password)` | Primarily `$2y$` bcrypt (plus un-logged-in 2.0 accounts still holding SHA-1) | Inspect hash prefix/length per row; tag `password_scheme` as `smf_bcrypt` or `smf_sha1` for transparent Argon2id upgrade on first login |
| **Alerts & Mentions** | Legacy `log_notify` only | `user_alerts`, `user_alerts_prefs`, `mentions` | Map `log_notify` subscriptions in both; import 2.1 alerts/mentions when tables exist |
| **Drafts** | Not in stock core | `user_drafts` | Import when table exists |
| **Attachments** | `{id_attach}_{file_hash}` (or unhashed legacy filenames in `attachmentUploadDir`), thumbnails as separate attachment rows (`attachment_type = 3`) | Multi-directory `attachmentUploadDir` JSON/serialized map + `{id_attach}_{file_hash}` + thumbnail rows (`attachment_type = 3`) | Resolve upload dir map cleanly, link thumbnail rows onto parent `attachments.thumbnail_key`, verify SHA-256 & missing files |
| **Membergroups & Permissions** | `membergroups`, `board_permissions`, `permission_profiles` | Same + `board_permissions_view` | Translate board-access view groups and permission keys into Boardwright `board_permissions` |
| **Charset & Entities** | Often `latin1` or `utf8` (`utf8mb3`) with HTML entities in `subject`/`body` | `utf8mb3` or `utf8mb4` with HTML entities | Normalize encoding to UTF-8; decode entity-escaped subjects cleanly while preserving raw BBCode structure |

---

## 3. Complete SMF 2.1 Stock Table Classification (73 Tables)

Every stock SMF 2.1 table (`install_2-1_mysql.sql`) is explicitly accounted for below so nothing is silently forgotten:

### Wave 1 — Read-Only Archive Import (13 tables)
Core entities required to render an authentic, searchable read-only archive:
- `categories` → `categories`
- `boards` → `boards` (including parent hierarchy `id_parent`, `child_level`, `count_posts`, `redirect`)
- `topics` → `topics`
- `messages` → `posts` (`body_raw` preserved verbatim with `body_format = 'smf_bbcode'`)
- `members` → `users` (including `passwd` scheme detection, timestamps, post counts, signatures, avatar fields)
- `membergroups` → `groups` (plus `id_group` / `additional_groups` → `user_groups`)
- `attachments` → `attachments` (linking thumbnail `id_thumb` rows and resolving avatars `attachment_type = 1`)
- `polls` → `polls`
- `poll_choices` → `poll_choices`
- `message_icons` → topic/post icon metadata or mapped tags
- `smileys`, `smiley_files` → smiley lookup table for `bw-bbcode`
- `settings` → selective safe mapping (forum title, guest access mode, time format, attachment limits)

### Wave 2 — Full Interactive & Moderation Import (30 tables)
Entities required for live community operation, privacy boundaries, PMs, and read state:
- **Permissions & Moderation:** `permissions`, `board_permissions`, `board_permissions_view`, `permission_profiles`, `moderators`, `moderator_groups`, `group_moderators`
- **Private Messages:** `personal_messages`, `pm_recipients`, `pm_labels`, `pm_labeled_messages`, `pm_rules`
- **Bans:** `ban_groups`, `ban_items`
- **Read State & Subscriptions:** `log_topics`, `log_boards`, `log_mark_read`, `log_notify`, `log_polls`
- **Profile Extensions, Alerts & Drafts:** `custom_fields`, `user_alerts`, `user_alerts_prefs`, `mentions`, `user_drafts`
- **Moderation Queue & Audit:** `approval_queue`, `log_reported`, `log_reported_comments`, `log_actions`, `log_member_notices`, `log_group_requests`

### Optional / Plugin Import (6 tables)
Handled when corresponding Boardwright plugins or optional modules are enabled:
- `user_likes` → post-v1.0 `bw-reactions` plugin import
- `log_activity` → `bw-activity` historical daily rollup import
- `calendar`, `calendar_holidays` → optional calendar plugin / skipped by default
- `subscriptions`, `log_subscribed` → optional paid-subscriptions plugin / skipped by default

### Intentionally Skipped — Ephemeral or SMF-Internal (24 tables)
Not migrated because they represent PHP runtime state, search caches, or SMF package metadata:
- `admin_info_files`, `background_tasks`, `log_banned`, `log_comments`, `log_digest`, `log_errors`, `log_floodcontrol`, `log_online`, `log_packages`, `log_scheduled_tasks`, `log_search_messages`, `log_search_results`, `log_search_subjects`, `log_search_topics`, `log_spider_hits`, `log_spider_stats`, `member_logins`, `mail_queue`, `package_servers`, `qanda`, `scheduled_tasks`, `sessions`, `spiders`, `themes`

> **Third-party SMF mod tables:** Any non-stock tables detected in the source database are surfaced during `boardwright audit smf` as an explicit **Unmapped / Third-Party Tables** section so admins know beforehand what mod data exists and whether a plugin importer handles it.

---

## 4. Legacy URL Compatibility Middleware

Real forums have years of internal cross-links inside post bodies (`[url=https://example.com/forum/index.php?topic=1234.msg56789#msg56789]`) as well as external bookmarks.

Because Boardwright preserves original SMF `topic_id`, `post_id`, `board_id`, `user_id`, and `attachment_id` values during import (and records any remapping in `legacy_id_map`), `bw-web` ships lightweight redirect middleware supporting:
- `?topic=<id>.msg<post_id>` → `/topics/<id>#post-<post_id>` (or computed page URL)
- `?topic=<id>.<offset>` → `/topics/<id>?offset=<offset>`
- `?board=<id>.<offset>` → `/boards/<id>?offset=<offset>`
- `?action=dlattach;topic=<t>;attach=<a>` → `/attachments/<a>`
- `?action=profile;u=<id>` → `/users/<id>`

---

## 5. Verification, Dry-Run & Delta Cutover

Every import workflow supports three safety guarantees:
1. **`--dry-run`:** Validates source schema, checks ID collisions, verifies attachment files on disk, and prints exact insert estimates without writing to PostgreSQL.
2. **Post-import Parity Report:** Compares source vs. target counts (users, boards, topics, posts, attachments, polls, PMs), verifies sample post rendering, and checks attachment SHA-256/byte integrity.
3. **Incremental Delta Sync (Wave 3):** Supports freezing/putting the source SMF site in maintenance mode, running a fast delta pass for posts/users/attachments created after the initial staging import timestamp, and flipping DNS/reverse-proxy with minimal downtime.
