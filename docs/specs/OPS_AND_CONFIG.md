# 08 — Operations, Configuration & Testing Specification

This specification defines Boardwright's configuration hierarchy (`boardwright.toml` + `BW__*` environment variables), unified `bw-cli` commands, single-binary and Docker deployments, reverse-proxy/subpath and Cloudflare/WAF hardening, observability, backup/key management, and testing/performance strategy.

---

## 1. Configuration Architecture

Boardwright cleanly splits configuration into two layers:
1. **Bootstrap & Infrastructure Config (`boardwright.toml` + `BW__*` Env Vars):** Server bind address, PostgreSQL DSN, storage/CDN paths, trusted proxy CIDRs, encryption keys, SMTP credentials, logging, and metrics. Loaded at startup and validated fail-fast.
2. **Live Community Settings (`settings` PostgreSQL Table):** Forum name, `allow_guest_access`, registration mode, pagination sizes, default post format, theme selection, and plugin toggles—editable live in `/admin/settings` without restarts.

### 1.1 Precedence Order
1. CLI flags (`--config`, `--bind`, etc.)
2. Environment variables (`BW__SECTION__KEY`, e.g., `BW__DATABASE__URL`, `BW__SECURITY__TOTP_ENCRYPTION_KEY`)
3. `boardwright.toml`
4. Built-in safe defaults

### 1.2 Annotated `boardwright.toml` Reference

```toml
[server]
bind = "127.0.0.1:8080"
shutdown_grace_seconds = 30
max_request_body_bytes = 16777216 # 16 MiB (covers multipart attachment uploads)

[site]
# Authoritative external URL (never derived from untrusted Host / X-Forwarded-Host headers)
public_url = "https://community.example.com/forum"
base_path = "/forum"                 # Use "/" for root deployment
legacy_base_paths = []               # Optional previous subpaths for legacy SMF redirects

[database]
url = "postgres://boardwright:secret@127.0.0.1:5432/boardwright"
max_connections = 20
min_connections = 2
acquire_timeout_seconds = 5

[storage]
data_dir = "./data"                  # Sharded LocalBlobStore root (attachments, thumbnails, avatars)
static_cdn_url = ""                  # Optional Wave 1 static asset CDN origin (unset by default)
media_cdn_url = ""                   # Optional public media CDN origin (public boards only)
x_accel_prefix = ""                  # Optional nginx internal location prefix (e.g. "/_internal_blobs")

# Wave 3 optional S3 / R2 object storage for BlobStore + presigned CDN redirects
# [storage.s3]
# bucket = "boardwright-media"
# region = "auto"
# endpoint = "https://<account>.r2.cloudflarestorage.com"
# presign_ttl_seconds = 300

[network]
# Direct TCP peers allowed to supply client IP forwarding headers
trusted_proxies = ["127.0.0.1/32", "::1/128"]
# "peer" | "x-forwarded-for" | "cf-connecting-ip" | "true-client-ip"
client_ip_header = "peer"

[security]
# 32-byte base64/hex AEAD keys (versioned key prefix supported; comma-separated or *_previous_keys for zero-downtime rotation)
totp_encryption_key = "v2:REPLACE_WITH_BASE64_32_BYTE_KEY"
totp_previous_keys = []
webhook_encryption_key = "v2:REPLACE_WITH_BASE64_32_BYTE_KEY"
webhook_previous_keys = []
secret_cipher = "cascade_v2"         # "cascade_v2" (XChaCha20-Poly1305 wrapping AES-256-GCM) | "xchacha20_v1"
max_concurrent_hashes = 4            # Bounded Argon2id/bcrypt semaphore (defaults to max(2, num_cpus))
argon2_memory_kib = 19456
argon2_iterations = 2
argon2_parallelism = 1

[theme]
themes_dir = "./themes"              # Disk themes + optional overrides for embedded default

[plugins] # Phase 4 drop-in WASM third-party plugin runtime & supply-chain security
plugins_dir = "./plugins"
wasm_enabled = true
wasm_max_memory_mib = 16
wasm_render_timeout_ms = 50
wasm_event_timeout_ms = 2000
allow_unsigned = false               # Require post-quantum signature (ML-DSA-87 and/or SLH-DSA-SHAKE-256f) by default
signature_policy = "any_pqc"         # "any_pqc" | "require_dual_pqc" (mandates both lattice ML-DSA-87 + hash-based SLH-DSA-SHAKE-256f)
registry_url = ""                    # Opt-in signed registry.json URL (empty = zero remote calls)
trusted_signing_keys = []            # Algorithm-prefixed PQC public keys: "mldsa87:<hex>", "slhdsa256f:<hex>"
auto_disable_revoked = false         # Auto-disable plugins matching signed registry revoked_hashes
circuit_breaker_failures = 10
circuit_breaker_window_seconds = 60

[webhooks]
allow_private_targets = false        # Keep false unless intentionally bridging to local LAN bots

[smtp] # Wave 3
enabled = false
host = "smtp.example.com"
port = 587
username = ""
password = ""
from_address = "noreply@example.com"
from_name = "Boardwright Forum"

[logging]
level = "info"                       # trace | debug | info | warn | error
format = "json"                      # json | pretty

[metrics]
enabled = false
bind = "127.0.0.1:9090"              # Separate internal listener; never exposed on public forum port
```

### 1.3 Fail-Fast Startup Validation
`boardwright serve` refuses to start (exit code `3`) if:
- `security.totp_encryption_key` or `security.webhook_encryption_key` is missing, placeholder, or invalid length (`!= 32` decoded bytes).
- `site.public_url` is missing or not a valid `http://` / `https://` URL.
- `site.base_path` contains invalid path characters or query/fragment delimiters.
- `network.client_ip_header != "peer"` while `network.trusted_proxies` is empty (prevents accidental open-trust misconfiguration).
- PostgreSQL connection or pending schema migration check fails.

---

## 2. Unified `boardwright` CLI (`bw-cli`) Reference

| Command | Wave | Purpose |
|---|---|---|
| `boardwright serve [--config boardwright.toml]` | W1+ | Starts HTTP server, buffered `view_count` flusher, and background `jobs` workers (W3) |
| `boardwright setup` | W3 (basic W1/2) | Interactive/non-interactive wizard generating `boardwright.toml`, 32-byte keys, DB migration, and initial Admin user (`--admin-user`, `--admin-email`, `--private`) |
| `boardwright migrate` | W1+ | Runs pending `bw-db` PostgreSQL migrations + plugin migrations cleanly and exits |
| `boardwright audit smf [OPTIONS]` | **W0** | Read-only SMF 2.0/2.1 audit + `bw-bbcode` corpus diagnostics (Markdown + JSON) |
| `boardwright import smf [--dry-run] [--wave 1\|2] [--delta]` | W1–W3 | Imports SMF 2.0/2.1 into PostgreSQL + `BlobStore` with sequence resets and parity check |
| `boardwright import verify [--mysql-url ...]` | W1+ | Standalone parity & integrity verification (row counts, sequences, counters, blobs, FTS) |
| `boardwright maintain recalculate-counters` | W1+ | Idempotently recomputes `topics`, `boards`, and `users` counters & `last_post_id` pointers |
| `boardwright maintain rerender-posts` | W1+ | Batch re-renders `body_html_cache` where `render_version < CURRENT_RENDER_VERSION` |
| `boardwright maintain rebuild-fts` | W1+ | Rebuilds `posts.search_tsv` using configured `search.ts_config` |
| `boardwright maintain prune-sessions` | W2+ | Deletes expired `sessions`, `auth_tokens`, `pending_2fa_challenges`, and stale `auth_lockouts` |
| `boardwright plugin <keygen\|list\|verify\|install\|disable>` | **P4** | Generate ML-DSA-87 keys, inspect/verify post-quantum `.bwp` bundles, install, or disable plugins |

---

## 3. Deployment Patterns & Reverse Proxy / Cloudflare Hardening

### 3.1 Single Binary + Systemd (Linux)
- Distribute a single compiled `boardwright` binary (embedded `themes/default/`, static `sqlx` migrations) alongside `boardwright.toml` and `./data/`.
- Run as an unprivileged system user (`boardwright:boardwright`) with `NoNewPrivileges=true`, `ProtectSystem=strict`, `ReadWritePaths=/var/lib/boardwright/data`, and `StateDirectory=boardwright`.

### 3.2 Docker Compose (`Dockerfile` + `docker-compose.yml`)
- **Multi-stage `Dockerfile`:** Builder (`rust:1-bookworm` or `cargo-chef`) → minimal runtime (`gcr.io/distroless/cc-debian12` or `debian:bookworm-slim` with `ca-certificates` + non-root UID `10001`).
- **`docker-compose.yml`:** Two services only—`postgres:16-alpine` (named volume, `pg_isready` healthcheck) and `boardwright` (bind-mounted `./data`, `./themes`, `boardwright.toml`, `HEALTHCHECK` calling `/healthz`).

### 3.3 Reverse Proxy Examples (Root & Subpath `/forum`)

**Caddy (Subpath `/forum`):**
```caddyfile
community.example.com {
    handle /forum* {
        reverse_proxy 127.0.0.1:8080
    }
}
```
*(Boardwright's `site.base_path = "/forum"` handles `/forum/...` directly without brittle path stripping—or strip prefix at proxy and adjust `base_path` consistently; native `base_path = "/forum"` is preferred so redirects and cookies always match cleanly.)*

**nginx (with `X-Accel-Redirect` zero-copy blob serving):**
```nginx
location /forum/ {
    proxy_pass http://127.0.0.1:8080/forum/;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
}

location /_internal_blobs/ {
    internal;
    alias /var/lib/boardwright/data/;
}
```

### 3.4 Cloudflare & WAF Origin Hardening Checklist
1. **Lock Origin Reachability:** Restrict origin ports `80`/`443` via host firewall exclusively to Cloudflare/WAF published IP ranges (or use **Cloudflare Tunnel `cloudflared`** with zero exposed public origin ports) plus **Authenticated Origin Pulls (mTLS)** when exposed directly.
2. **Proxy Config:** Populate `network.trusted_proxies` with your local proxy / Cloudflare CIDR ranges (managed via config file—never auto-fetched silently) and set `network.client_ip_header = "cf-connecting-ip"` (or `"x-forwarded-for"` if terminated via nginx first).
3. **Verify Edge Caching Rules:** Ensure Cloudflare does **not** use "Cache Everything" rules over HTML pages. Boardwright emits `Cache-Control: private, no-store` and `Vary: Cookie` on all authenticated routes and private-forum responses.
4. **Fail2ban / CrowdSec Integration:** Point Fail2ban/CrowdSec at Boardwright's JSON logs matching `event == "auth.login_failed"` or `"auth.lockout_triggered"` to ban persistent credential-stuffing IPs at the host firewall or Cloudflare WAF API.

---

## 4. Observability, Health Endpoints & Graceful Shutdown

- **Structured Logging (`tracing`):**
  - Every HTTP request gets an `X-Request-Id` span with method, matched route template (never raw query tokens!), status code, latency (`ms`), and resolved `client_ip` on auth/security events.
  - **Zero Secrets in Logs:** Passwords, `bw_session` tokens, CSRF secrets, TOTP codes/secrets, private feed tokens, and DB/SMTP DSN passwords are never logged.
- **Health Probes:**
  - `GET {base_path}/healthz` → `200 OK` `{"status":"ok"}` (process alive).
  - `GET {base_path}/readyz` → verifies `SELECT 1` on PostgreSQL (with `2s` timeout) and `BlobStore` directory accessibility; returns `200` or `503`. Never exposes version numbers, user counts, or forum metadata.
- **Metrics (`/metrics`, Disabled by Default):**
  - Optional Prometheus metrics served on a separate loopback/internal listener (`metrics.bind = "127.0.0.1:9090"`): HTTP request latency histograms, active DB pool connections, `jobs` queue depth by `kind`/`status`, buffered `view_count` queue size, and auth failure/lockout counters.
- **Graceful Shutdown (`SIGTERM` / `SIGINT`):**
  1. Stop accepting new TCP connections; signal readiness probe `503`.
  2. Drain in-flight HTTP requests up to `server.shutdown_grace_seconds` (`30s`).
  3. Flush buffered `view_count` topic deltas to PostgreSQL.
  4. Signal background `jobs` workers to finish current unit of work (or release locks cleanly).
  5. Close PostgreSQL connection pool and exit `0`.

---

## 5. Backup, Restore & Key Management Runbook

### 5.1 Complete Backup Set
A consistent Boardwright backup requires **all four** components:
1. **PostgreSQL Database:** `pg_dump -Fc -f boardwright.dump "$DATABASE_URL"` (small and fast since binaries live outside PostgreSQL).
2. **BlobStore Data Directory:** `storage.data_dir` (`attachments/`, `thumbnails/`, `avatars/`) or S3/R2 bucket snapshot.
3. **Custom Disk Themes & Plugins:** `theme.themes_dir` (disk themes/overrides) and `plugins.plugins_dir` (installed third-party WASM plugin bundles).
4. **Config & Encryption Keys:** `boardwright.toml` / secret store containing `totp_encryption_key` and `webhook_encryption_key`.

### 5.2 Key Rotation & Disaster Recovery Warning
- `totp_encryption_key` and `webhook_encryption_key` are prefixed with key versions (`v1:...`). Supporting `security.previous_decryption_keys` enables zero-downtime key rotation (`v1` → `v2` via a CLI re-encryption task).
- **Critical Warning:** Losing `totp_encryption_key` without a backup makes stored 2FA secrets unreadable—operators would have to run an emergency 2FA reset across affected accounts. Store keys in a password manager / encrypted secrets vault separate from DB dumps!

---

## 6. Testing, Security Audit & Performance Budget Strategy

### 6.1 Test Pyramid (All Synthetic Fixtures in Tracked Repo)

| Layer | Target Crate(s) | Tooling & Scope |
|---|---|---|
| **Parser & Sanitizer Unit + Fuzz Tests** | `bw-bbcode` | Pure Rust tests (zero DB): SMF tag catalog, entity decode-once XSS defense, block-boundary nesting recovery, cross-post `[attach]` IDOR, FTS plaintext extraction, and `cargo-fuzz` panic/DoS harness |
| **Domain Unit Tests** | `bw-core` | Pure Rust tests: RBAC deny-wins + board-mod bundle + topic reply ban, private-forum evaluator refusal, 3-tier read-state cutoff math, login lockout escalation math, `@mention` board-permission filtering |
| **PostgreSQL Integration Tests** | `bw-db` | `#[sqlx::test]` against ephemeral local `postgres:16-alpine` databases: migrations, `FOR UPDATE SKIP LOCKED` job claim, concurrent Mark Read race, counter/FTS triggers, `EXPLAIN` index assertions |
| **Synthetic Migration Tests** | `bw-import`, `bw-import-smf` | 100% synthetic SMF 2.0 & 2.1 SQL/MySQL test fixtures covering SHA-1/bcrypt hashes, inverted `count_posts`, PHP/JSON `attachmentUploadDir`, PM BCC splitting, `--dry-run`, `--delta`, and parity checks |
| **HTTP & Security Integration Tests** | `bw-web` | Axum `Router::oneshot` tests: private-forum route matrix (every route returns `302`/`401` when unauthenticated), CSRF rejection, spoofed `CF-Connecting-IP` rejection from untrusted peers, SVG `sandbox` headers, legacy URL redirects, subpath `/forum` routing, multi-theme `retro-bbs` rendering |

### 6.2 Quantitative Performance & Footprint Targets

| Metric | Target | Wave Gate |
|---|---|---|
| `bw-bbcode` corpus throughput | `>= 25,000` posts/sec across multi-core workers, `0` panics | Wave 0 |
| Steady-state server RAM (idle / light load) | `~30–80 MB` RSS | Wave 1 |
| SSR Topic / Board View latency (`p95`) | `< 20 ms` (warm PostgreSQL pool, cached `body_html_cache`) | Wave 1 |
| Permission-filtered PostgreSQL FTS (`p95`) | `< 80 ms` at `400k+` posts | Wave 1 |
| Rate-limited login flood (`100 req/s` invalid logins) | Blocked at Layer A/B before Argon2id semaphore; CPU/RAM remain bounded | Wave 2 |
