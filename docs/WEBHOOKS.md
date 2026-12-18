# Boardwright Outgoing Webhooks Guide

Boardwright can deliver asynchronous, cryptographically signed HTTP `POST` webhooks for forum and security events. Webhooks are managed under **Admin → Webhooks** (`/admin/webhooks`) and gated by the **Outgoing Signed Webhooks** toggle in `/admin/features`.

---

## 1. Supported Events

| Event Name | Trigger |
|---|---|
| `post.created` | A new approved reply is published |
| `post.deleted` | A post is soft-deleted |
| `topic.created` | A new approved topic is published |
| `topic.moved` | A moderator moves a topic to another board |
| `user.registered` | A new member account is created |
| `report.created` | A member submits a post report |
| `warning.issued` | Staff issues a member warning |
| `ban.created` | Staff creates a ban rule |
| `security.login_spray` | Anti-hammering guard detects a distributed login spray |
| `security.plugin_tampered` | Startup or periodic check quarantines a tampered disk plugin |
| `webhook.ping` | Manual test ping triggered from `/admin/webhooks` |

---

## 2. Envelope JSON Format

```json
{
  "id": "550e8400-e29b-41d4-a716-446655440000",
  "event": "topic.created",
  "occurred_at": "2026-12-18T12:00:00Z",
  "forum": {
    "name": "Boardwright Forum",
    "url": "https://forum.example.org"
  },
  "data": {
    "topic_id": 42,
    "board_id": 3
  }
}
```

---

## 3. HTTP Headers & Dual-Hash HMAC Verification

Every delivery includes:

- `Content-Type: application/json`
- `X-Boardwright-Event`: Event name (e.g. `topic.created`)
- `X-Boardwright-Delivery`: Unique delivery UUID (use for idempotency)
- `X-Boardwright-Timestamp`: Unix epoch seconds (`i64`)
- `X-Boardwright-Signature`: `sha256=<hex(HMAC-SHA256(secret, "{timestamp}.{raw_body}"))>`
- `X-Boardwright-Signature-512`: `sha512=<hex(HMAC-SHA512(secret, "{timestamp}.{raw_body}"))>`

### Verification Example (Node.js)

```js
import crypto from "node:crypto";

export function verifyBoardwrightWebhook(headers, rawBodyBuffer, secret) {
  const ts = headers["x-boardwright-timestamp"];
  const sig = headers["x-boardwright-signature"];
  if (!ts || !sig) return false;

  // Reject replays older than 5 minutes
  if (Math.abs(Math.floor(Date.now() / 1000) - Number(ts)) > 300) return false;

  const expected =
    "sha256=" +
    crypto
      .createHmac("sha256", secret)
      .update(`${ts}.`)
      .update(rawBodyBuffer)
      .digest("hex");

  const a = Buffer.from(sig);
  const b = Buffer.from(expected);
  return a.length === b.length && crypto.timingSafeEqual(a, b);
}
```

---

## 4. Delivery & Security Guardrails

- **SSRF protection:** Webhook destinations must resolve to publicly routable IP addresses; loopback, RFC1918 private networks, and link-local addresses are blocked.
- **Retries:** Failed deliveries retry with exponential backoff (`30s`, `2m`, `10m`, `30m`, `60m`) via PostgreSQL's background `jobs` worker.
- **Secrets at rest:** Webhook signing secrets are encrypted in PostgreSQL using `security.webhook_encryption_key` (Dual-AEAD `cascade_v2` by default).

