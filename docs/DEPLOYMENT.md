# Boardwright Deployment & Operations Guide (`v1.0`)

## 1. Quick Single-Binary Setup

```bash
# Interactive or non-interactive config, migrations & initial Admin setup
boardwright setup \
  --database-url "postgres://boardwright:secret@127.0.0.1:5432/boardwright" \
  --site-name "Community Forum" \
  --public-url "https://community.example.com" \
  --admin-user "admin" \
  --admin-email "admin@example.com"

boardwright serve --config boardwright.toml
```

Recommended systemd unit (`/etc/systemd/system/boardwright.service`):
```ini
[Service]
User=boardwright
Group=boardwright
WorkingDirectory=/var/lib/boardwright
ExecStart=/usr/local/bin/boardwright serve --config /etc/boardwright/boardwright.toml
Restart=always
NoNewPrivileges=true
ProtectSystem=strict
ReadWritePaths=/var/lib/boardwright/data /var/lib/boardwright/plugins
```

---

## 2. Docker Compose & Fast Small Deploys

```bash
cp boardwright.toml.example boardwright.toml # or generate via `boardwright setup`
docker compose up -d --build
```

### Rapid Updates (Themes vs. Rust Code)
- **HTML/CSS/JS theme tweaks (zero compile, zero restart):** Because `./themes` is mounted into `/var/lib/boardwright/themes`, sync updated theme files and click **Reload Themes** in `/admin/themes` to hot-reload templates in place.
- **Prebuilt GHCR images (fast layer-cached pulls & rollbacks):** Release tags (`v*`) publish layer-cached images to `ghcr.io/blueblock/boardwright:<tag>`, so updating a server pulls only the changed binary layer (`docker compose pull && docker compose up -d`) and rolling back is a single tag change.

---

## 3. Reverse Proxies (Root & Subpath `/forum`)

### Caddy (Subpath Example)
```caddyfile
community.example.com {
    handle /forum* {
        reverse_proxy 127.0.0.1:8080
    }
}
```
Set `[site] public_url = "https://community.example.com/forum"` and `base_path = "/forum"`.

### nginx (with `X-Accel-Redirect`)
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

---

## 4. Cloudflare / WAF Origin Hardening

1. Restrict origin ports `80`/`443` via host firewall exclusively to Cloudflare/proxy IP ranges or use `cloudflared`.
2. Populate `[network] trusted_proxies` and set `client_ip_header = "cf-connecting-ip"`.
3. Never use "Cache Everything" on HTML responses — Boardwright emits `Cache-Control: private, no-store` and `Vary: Cookie` on authenticated/private routes.
4. Expose Prometheus `/metrics` only on loopback (`[metrics] enabled = true`, `bind = "127.0.0.1:9090"`).

---

## 5. Backups & Zero-Downtime Key Rotation

Always back up together:
1. PostgreSQL (`pg_dump -Fc -f boardwright.dump "$DATABASE_URL"`).
2. `storage.data_dir` (or your S3/R2 bucket).
3. Custom `./themes/` and `./plugins/`.
4. `boardwright.toml` (specifically `totp_encryption_key` and `webhook_encryption_key`).

### Rotating Secret Encryption Keys (Zero Downtime)
Boardwright encrypts TOTP and webhook secrets using **`v2:` Dual-AEAD Cascade** (`XChaCha20-Poly1305` wrapping `AES-256-GCM` with `HKDF-SHA512` subkeys) while transparently decrypting older `v1:` rows and previous keys:

1. Move your current key into `totp_previous_keys = ["v1:..."]` (or `webhook_previous_keys`) and set a fresh 32-byte key in `totp_encryption_key = "v2:..."`.
2. Restart Boardwright (all existing secrets continue working immediately).
3. Re-encrypt all rows online:
   ```bash
   boardwright maintain rotate-secrets --config boardwright.toml
   ```
4. Once `0` legacy rows remain, remove the retired key from `*_previous_keys`.

### Dual-Family Post-Quantum Plugin Signing
Generate both **FIPS 204 ML-DSA-87** (lattice) and **FIPS 205 SLH-DSA-SHAKE-256f** (stateless hash-based) signing keys with:
```bash
boardwright plugin keygen --algo dual --out-dir ./signing-keys
```
To require **both** independent post-quantum families on every `.bwp` bundle, set `[plugins] signature_policy = "require_dual_pqc"`.

