# Boardwright — Contributor & Agent Guidelines

This document defines mandatory engineering, clean-room, and privacy rules for everyone (human contributors and AI coding agents) working in the Boardwright repository.

## Hard Constraints

### 1. Privacy & Redaction Rule
- **Never** include any private forum name, domain, hostname, server IP, member username, email address, private database name, raw post sample from a private site, or local operator workspace path in any tracked file, code comment, test fixture, commit message, PR, or issue.
- Private operator handoff notes, local test-database connection strings, and private corpus benchmark results belong **exclusively** inside `.local/` (which is git-ignored via `.gitignore`).
- Before committing any change, run a quick scan across staged/tracked files to verify no private identifiers or `.local/` contents leaked into the tracked tree.
- Test fixtures committed to the repository must be **100% synthetic** or derived solely from public documentation.

### 2. Clean-Room Implementation Rule
- **Never** copy, translate, adapt, or port PHP source code from SMF or any other forum software into Boardwright.
- Interoperability with SMF is strictly limited to reading documented database schemas, public BBCode tag syntax, password-hash formats, attachment file naming conventions, and public URL query formats.
- All code in this repository is original and licensed under `MIT OR Apache-2.0`.

### 3. Architecture & Scope Discipline
- Follow the active architectural decisions in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and boundaries in [docs/NON_GOALS.md](docs/NON_GOALS.md):
  - **PostgreSQL only** through v1.0 (do not add SQLite dual-dialect abstractions prematurely).
  - **PostgreSQL Full-Text Search** (`tsvector` + GIN) first; no mandatory external search daemon for v1.0.
  - **MiniJinja + HTMX** server-rendered HTML; keep custom JavaScript focused on progressive enhancements (composer, lightbox, live preview).
  - **Compile-time Rust trait plugins (Phases 1–3) + sandboxed drop-in WASM runtime (`extism`) + outgoing signed webhooks in v1.0 (Phase 4).**
  - **Preserve historical BBCode verbatim** via `body_format`; never lossily convert BBCode to Markdown during migration.
- Work strictly according to the phase sequence in [docs/ROADMAP.md](docs/ROADMAP.md) and [docs/specs/IMPLEMENTATION_PLAN.md](docs/specs/IMPLEMENTATION_PLAN.md) (**Core Product First:** Phase 1 standalone forum → Phase 2 interactive beta → Phase 3 migration suite → Phase 4 v1.0 production polish).

## Session Start Read Order

When starting work in this repository, read in this order:
1. `AGENTS.md` (this file)
2. [docs/ROADMAP.md](docs/ROADMAP.md)
3. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
4. [docs/SMF_MIGRATION_DESIGN.md](docs/SMF_MIGRATION_DESIGN.md)
5. [docs/NON_GOALS.md](docs/NON_GOALS.md)
6. [docs/specs/README.md](docs/specs/README.md) (and the relevant specs under `docs/specs/` for your current slice)
7. If present on the local machine, `.local/HANDOFF-PRIVATE.md` (strictly read-only context; never copy its private details into tracked files).

## Engineering Quality Standards

- Keep domain logic in `bw-core`, decoupled from HTTP (`bw-web`) and SQL (`bw-db`).
- Write unit tests for permission evaluation, read-state cutoff edge cases, BBCode parsing/sanitization (especially XSS vectors and malformed nesting), and password hash verification/upgrade paths.
- **Bug-to-Regression-Test Rule:** Every confirmed bug fix (backend, template/HTML, CSS/JS, CLI, or importer) MUST add a regression test (unit, HTTP/DB integration, or Playwright E2E) that would have failed before the fix. Do not close a bug without automated regression coverage.
- **Verification Gates (No Silent Skips):**
  - Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` with `BW_REQUIRE_E2E=1` (PostgreSQL + MySQL) so all 5 importer E2E suites and `bw-cli` binary tests execute rather than skipping.
  - When modifying SMTP, S3, or Meilisearch code, run `BW_REQUIRE_EXTERNAL_SERVICES=1 cargo test -p bw-web --test external_services_tests` against Mailpit, `versity/versitygw` (do not use `minio/minio:latest`), and Meilisearch.
  - When modifying templates, CSS, or client JS (`themes/`), run the tracked Playwright E2E suite (`node tests/e2e/run-e2e.mjs`) and inspect the generated offline gallery (`tests/e2e/output/screenshots/index.html`).
- **Docker & Test Container Hygiene:**
  - **Never auto-start Docker Desktop** (`Docker Desktop.exe`, `docker desktop start`, etc.) from scripts or agent commands. If the Docker daemon is not already running, fail fast with a clear message instead of launching Docker Desktop silently.
  - **Never invent ad-hoc versioned container names** (such as `bw-v156-pg`, `bw-v156-mysql`, etc.) with raw `docker run` commands.
  - Always run Docker-backed verification through the canonical ephemeral test runner (`./scripts/test-e2e-db.sh run -- ...` on Linux/macOS or `.\scripts\test-e2e-db.ps1 run -- ...` on Windows, backed by `docker-compose.test.yml` with fixed `bw-test-*` container names, `restart: "no"`, and guaranteed `down -v --remove-orphans` teardown in a `trap`/`finally` block) — or against a pre-configured `DATABASE_URL` / `TEST_DATABASE_URL` / remote test host when provided.
  - Use `--external` / `-External` on the runner for Mailpit, `versity/versitygw`, and Meilisearch external-service tests, and verify zero `bw-test-*` containers remain after test runs complete.
- Use `sqlx` parameterized queries exclusively; never interpolate untrusted input into SQL.
- Sanitize all rendered user HTML through `ammonia` with an explicit allowlist.
