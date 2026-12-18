# Security Policy

## Supported Versions

Security fixes are applied to the `main` branch and included in the latest tagged release and container image.

| Version | Supported |
| --- | --- |
| Latest release / `main` | Yes |
| Older releases | No |

## Reporting a Vulnerability

**Please do not report security vulnerabilities through public GitHub issues.**

Instead, report them privately using GitHub Security Advisories:

- [Report a vulnerability](https://github.com/BlueBlock/boardwright/security/advisories/new)

Please include as much of the following as you can:

- The affected crate or component (e.g., `bw-web`, `bw-core`, `bw-bbcode`, `bw-db`, `bw-plugins`, `bw-cli`, or an importer crate) and version/commit.
- A clear description of the issue and its security impact.
- Minimal reproduction steps (for example, a sanitized BBCode/Markdown payload, HTTP request, or CLI invocation).

You can expect an initial acknowledgement within 5 business days and updates as the issue is investigated and resolved.

## Scope

Security reports are especially welcome for:

- **Authentication, sessions & access control** — privilege escalation, board/topic visibility bypasses, private-mode leaks, CSRF, session fixation, password hashing/upgrade, or 2FA/TOTP flaws in `bw-core` and `bw-web`.
- **Content rendering & XSS** — BBCode or Markdown parser/sanitizer bypasses, template injection, or CSP/header weaknesses in `bw-bbcode` and `bw-web`.
- **Uploads, media & outbound requests** — path traversal, MIME/content-type sniffing, zip/decompression bombs, or SSRF in attachment handling, webhooks, or external integrations.
- **Plugin sandbox** — escaping or abusing host capabilities in the WASM plugin runtime (`bw-plugins`).
- **Database & importers** — SQL injection, unsafe deserialization, or untrusted input handling in `bw-db` and `bw-import-*`.
- **Container & supply-chain integrity** — build, dependency, or GHCR image distribution issues.
