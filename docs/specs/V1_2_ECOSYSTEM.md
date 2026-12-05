# Boardwright — v1.2 "Ecosystem, Federation & Importers" Specification

> **Status:** Complete (Implemented & verified with unit + integration tests)
> **Scope:** Post-v1.1 ecosystem capabilities from [ROADMAP.md](../ROADMAP.md):
> 1. **PQ-Signed Community Center Static Plugin Registry** (zero centralized lock-in, FIPS 204 ML-DSA-87 + FIPS 205 SLH-DSA-SHAKE-256f dual-family signed `index.json`, CLI builder/verifier, and Admin one-click installer).
> 2. **Opt-In ActivityPub Federation Bridge** (WebFinger, NodeInfo 2.1, per-board `Group` Actors + Outbox + Public `Note` objects, HTTP-Signature-checked Inbox `Follow`/`Undo`, encrypted actor keypairs, and strictly disabled in Private Forum Mode or restricted boards).
> 3. **Clean-Room `bw-import-phpbb` Adapter** (read-only phpBB 3.3 MySQL auditor, clean-room BBCode UID/XML normalizer, `$2y$`/`$argon2id$` password mapping, and `bw-import` IR loader).

---

## 1. PQ-Signed Community Center Static Plugin Registry

### Design Goals
- **Zero centralized service required:** Any community, organization, or mirror can host a static `index.json` + `.bwp` files on GitHub Pages, S3/R2, or plain HTTPS/local storage.
- **Post-Quantum Supply-Chain Security:** Registry envelopes are signed using Boardwright's dual-family PQ signing stack (**FIPS 204 ML-DSA-87** lattice + **FIPS 205 SLH-DSA-SHAKE-256f** hash-based) and every `.bwp` entry pins both `sha512` and `sha256` digests of the `.bwp` archive plus `wasm_sha256`.
- **Install vs. Enable Separation:** Installing a plugin from the registry extracts verified files into `plugins/<id>/` in a **disabled** state so the administrator explicitly reviews requested capabilities in `/admin/plugins` before enabling.

### Envelope Schema (`RegistryEnvelope`)
- `schema_version`: `2`
- `index_json`: canonical UTF-8 JSON string of `RegistryIndex` (`registry_name`, `generated_at`, `plugins: Vec<RegistryPluginEntry>`).
- `signatures`: `Vec<RegistrySignatureEntry>` (`algorithm`: `"ml-dsa-87"` | `"slh-dsa-shake-256f"`, `key_id`, `public_key_b64`, `signature_b64`).

### CLI & Admin Endpoints
- `boardwright plugin registry build --bwp-dir <DIR> --base-url <URL> --out <FILE> --ml-dsa-key <KEY> [--slh-dsa-key <KEY>]`
- `boardwright plugin registry verify --index <FILE> [--trusted-key <KEY>...]`
- `POST /admin/plugins/registry/config` — saves `plugins.registry_url` & trusted registry keys in `site_settings`.
- `POST /admin/plugins/registry/install` — SSRF-checked fetch of registry envelope + `.bwp`, verifies PQ signatures & SHA-512/SHA-256 digests, extracts safely into `plugins/<id>/`.

---

## 2. Opt-In ActivityPub Federation Bridge

### Strict Privacy & Isolation Invariants
- **Off by default:** `federation.enabled = false`.
- **Private Forum Mode Hard Gate:** If `site.allow_guest_access = false`, ALL federation routes (`/.well-known/webfinger`, `/.well-known/nodeinfo`, `/federation/*`) immediately return `404 Not Found` and zero outbound federation jobs are enqueued.
- **Per-Board RBAC Hard Gate:** Only boards where `GUEST_GROUP_ID` holds `board.view` are discoverable via WebFinger, exposed as `Group` actors, or included in outboxes/fanout. Unapproved or soft-deleted posts are never exposed.

### Protocol Surface
- `GET /.well-known/webfinger?resource=acct:<handle>@<host>`:
  - `forum@<host>` → Site `Application` actor (`/federation/actor`)
  - `<board-slug>@<host>` or `board-<id>@<host>` → Public Board `Group` actor (`/federation/boards/{id}`)
- `GET /.well-known/nodeinfo` & `GET /federation/nodeinfo/2.1` → NodeInfo 2.1 metadata.
- `GET /federation/actor` & `GET /federation/boards/{id}` → ActivityPub `Application`/`Group` JSON-LD (`application/activity+json`) with actor public key (P-256 SPKI PEM + ML-DSA-87 PQ `assertionMethod`), `inbox`, `outbox`, and `followers`.
- `GET /federation/boards/{id}/outbox` → `OrderedCollection` of public `Create(Note)` items.
- `GET /federation/boards/{id}/followers` → `OrderedCollection` (`totalItems`).
- `GET /federation/posts/{id}` → ActivityPub `Note` object (sanitized HTML, `url`, `attributedTo`, `published`).
- `POST /federation/boards/{id}/inbox` & `POST /federation/inbox`:
  - Validates `Digest: SHA-256=...` against raw body bytes and requires an HTTP `Signature` header.
  - Handles `Follow` (persists to `ap_followers` & enqueues `"ap.deliver"` `Accept` job) and `Undo(Follow)` (deletes follower).
- Background worker jobs (`bw-web::worker`):
  - `"ap.deliver"` — SSRF-safe signed HTTP POST to a remote inbox.
  - `"ap.fanout"` — fans out `Create(Note)` to active followers of a public board on new approved topics/replies.

---

## 3. Clean-Room `bw-import-phpbb` Adapter

### Clean-Room Scope
- 100% original Rust reading only documented public phpBB 3.3 MySQL/MariaDB tables (`phpbb_users`, `phpbb_forums`, `phpbb_topics`, `phpbb_posts`, `phpbb_attachments`, `phpbb_groups`).
- **BBCode Normalizer (`normalize_phpbb_bbcode`):**
  - Unwraps phpBB 3.2/3.3 s9e XML envelopes (`<t>...</t>` and `<r>...<s>[tag]</s>...<e>[/tag]</e>...</r>`).
  - Strips legacy phpBB 3.0/3.1 UID suffixes (`[b:1a2b3c4d]` → `[b]`, `[quote=&quot;alice&quot;:1a2b3c4d]` → `[quote=alice]`).
  - Decodes standard XML entities (`&lt;`, `&gt;`, `&amp;`, `&quot;`, `&#39;`).
- **Password Scheme Mapping:**
  - `$argon2id$...` → `PasswordScheme::Argon2id` (native verification).
  - `$2y$` / `$2a$` / `$2b$` → `PasswordScheme::SmfBcrypt` (transparent verify-and-rehash to Argon2id on first login).
  - Legacy `$H$` / `$P$` phpass hashes → counted in audit report and marked for password reset.
- **CLI Subcommands:**
  - `boardwright audit phpbb --mysql-url <DSN> --prefix phpbb_ [--output-md <FILE>] [--output-json <FILE>]`
  - `boardwright import phpbb --mysql-url <DSN> --database-url <PG_DSN> --prefix phpbb_ [--files-dir <PATH>] [--dry-run]`
