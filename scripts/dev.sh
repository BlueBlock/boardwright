#!/usr/bin/env bash
set -euo pipefail

# One-line local development launcher for Boardwright (Linux/macOS).

FRESH=0
POSTS=1000
USERS=25
PORT=8099
PG_PORT=55433
NO_OPEN=0
RELEASE=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --fresh) FRESH=1; shift ;;
    --posts) POSTS="$2"; shift 2 ;;
    --users) USERS="$2"; shift 2 ;;
    --port) PORT="$2"; shift 2 ;;
    --pg-port) PG_PORT="$2"; shift 2 ;;
    --no-open) NO_OPEN=1; shift ;;
    --release) RELEASE=1; shift ;;
    *) echo "Unknown option: $1" >&2; exit 2 ;;
  esac
done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$REPO_ROOT"

CONTAINER_NAME="boardwright-dev-pg"
DB_URL="postgres://postgres:postgres@127.0.0.1:${PG_PORT}/boardwright_dev"
URL="http://127.0.0.1:${PORT}"

if ! command -v docker >/dev/null 2>&1; then
  echo "Docker is required to run the local Postgres container ($CONTAINER_NAME)." >&2
  exit 1
fi

if [[ "$FRESH" -eq 1 ]]; then
  echo "[dev] Removing existing container '$CONTAINER_NAME' (--fresh)..."
  docker rm -f "$CONTAINER_NAME" >/dev/null 2>&1 || true
fi

STATE="$(docker ps -a --filter "name=^/${CONTAINER_NAME}$" --format "{{.State}}" | head -n1 || true)"
if [[ -n "$STATE" ]]; then
  BOUND_PG_PORT="$(docker inspect -f '{{if index .HostConfig.PortBindings "5432/tcp"}}{{(index (index .HostConfig.PortBindings "5432/tcp") 0).HostPort}}{{end}}' "$CONTAINER_NAME" 2>/dev/null || true)"
  if [[ "$STATE" == "created" || "$BOUND_PG_PORT" != "$PG_PORT" ]]; then
    echo "[dev] Recreating container '$CONTAINER_NAME' on 127.0.0.1:${PG_PORT}..."
    docker rm -f "$CONTAINER_NAME" >/dev/null 2>&1 || true
    STATE=""
  fi
fi

if [[ "$STATE" == "running" ]]; then
  echo "[dev] Reusing running Postgres container '$CONTAINER_NAME' (127.0.0.1:${PG_PORT})."
elif [[ -n "$STATE" ]]; then
  echo "[dev] Starting existing Postgres container '$CONTAINER_NAME' (127.0.0.1:${PG_PORT})..."
  docker start "$CONTAINER_NAME" >/dev/null
else
  echo "[dev] Creating Postgres container '$CONTAINER_NAME' on 127.0.0.1:${PG_PORT}..."
  docker run -d \
    --name "$CONTAINER_NAME" \
    -e POSTGRES_USER=postgres \
    -e POSTGRES_PASSWORD=postgres \
    -e POSTGRES_DB=boardwright_dev \
    -p "127.0.0.1:${PG_PORT}:5432" \
    postgres:16-alpine >/dev/null
fi

READY=0
for _ in $(seq 1 30); do
  if docker exec "$CONTAINER_NAME" pg_isready -U postgres -d boardwright_dev >/dev/null 2>&1; then
    READY=1
    break
  fi
  sleep 0.5
done
if [[ "$READY" -ne 1 ]]; then
  echo "PostgreSQL container '$CONTAINER_NAME' did not become ready in time." >&2
  exit 1
fi

if [[ "$RELEASE" -eq 1 ]]; then
  echo "[dev] Building bw-cli (release)..."
  cargo build --release -p bw-cli
  BIN="$REPO_ROOT/target/release/boardwright"
else
  echo "[dev] Building bw-cli (debug)..."
  cargo build -p bw-cli
  BIN="$REPO_ROOT/target/debug/boardwright"
fi

export DATABASE_URL="$DB_URL"
export BW__SERVER__BIND="127.0.0.1:${PORT}"
export BW__SITE__PUBLIC_URL="$URL"
export BW__SECURITY__TOTP_ENCRYPTION_KEY="${BW__SECURITY__TOTP_ENCRYPTION_KEY:-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef}"
export BW__SECURITY__WEBHOOK_ENCRYPTION_KEY="${BW__SECURITY__WEBHOOK_ENCRYPTION_KEY:-abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789}"

echo "[dev] Applying migrations..."
"$BIN" migrate

USER_COUNT="$(docker exec "$CONTAINER_NAME" psql -U postgres -d boardwright_dev -t -A -c "SELECT COUNT(*) FROM users;" | tr -d '[:space:]')"
if [[ "$USER_COUNT" == "0" ]]; then
  echo "[dev] Seeding $POSTS synthetic posts and $USERS synthetic users..."
  "$BIN" dev seed --posts "$POSTS" --users "$USERS"
else
  echo "[dev] Database already seeded ($USER_COUNT users); pass --fresh to reset."
fi

if [[ "$NO_OPEN" -eq 0 ]]; then
  (
    for _ in $(seq 1 30); do
      if curl -fsS "${URL}/healthz" >/dev/null 2>&1; then
        if command -v xdg-open >/dev/null 2>&1; then
          xdg-open "$URL" >/dev/null 2>&1 || true
        elif command -v open >/dev/null 2>&1; then
          open "$URL" >/dev/null 2>&1 || true
        fi
        break
      fi
      sleep 0.5
    done
  ) &
fi

echo
echo "Boardwright local dev server running at $URL (Ctrl+C to stop)"
echo "Dev switcher dropdown enabled in top header (password for seeded users: synthetic-dev-password)"
echo

exec "$BIN" serve --dev-switcher
