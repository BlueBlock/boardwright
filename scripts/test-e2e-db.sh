#!/usr/bin/env bash
# Canonical ephemeral Docker test-service runner for Boardwright.
# Manages `docker-compose.test.yml` (`bw-test-pg`, `bw-test-mysql`, plus optional
# `--external` services: Mailpit, VersityGW S3, and Meilisearch).
#
# - Fail-fast: NEVER auto-starts Docker Desktop. Exits immediately if Docker is unreachable.
# - Guaranteed teardown: in `run` mode, always runs `down -v --remove-orphans` via `trap`
#   even when tests fail or receive SIGINT/SIGTERM.
#
# Usage:
#   ./scripts/test-e2e-db.sh run                                  # cargo test --workspace
#   ./scripts/test-e2e-db.sh run -- cargo test -p bw-web          # custom command
#   ./scripts/test-e2e-db.sh run --external                       # external_services_tests
#   ./scripts/test-e2e-db.sh up [--external]
#   ./scripts/test-e2e-db.sh down
#   ./scripts/test-e2e-db.sh clean

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
COMPOSE_FILE="${REPO_ROOT}/docker-compose.test.yml"
PROJECT_NAME="boardwright-test"

MODE="run"
EXTERNAL=0

if [[ $# -gt 0 ]]; then
  case "$1" in
    run|up|down|clean)
      MODE="$1"
      shift
      ;;
  esac
fi

while [[ $# -gt 0 ]]; do
  case "$1" in
    --external)
      EXTERNAL=1
      shift
      ;;
    --)
      shift
      break
      ;;
    -h|--help)
      sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      break
      ;;
  esac
done

export BW_TEST_PG_PORT="${BW_TEST_PG_PORT:-55432}"
export BW_TEST_MYSQL_PORT="${BW_TEST_MYSQL_PORT:-53306}"
export BW_TEST_SMTP_PORT="${BW_TEST_SMTP_PORT:-11025}"
export BW_TEST_MAILPIT_PORT="${BW_TEST_MAILPIT_PORT:-18025}"
export BW_TEST_S3_PORT="${BW_TEST_S3_PORT:-19000}"
export BW_TEST_MEILI_PORT="${BW_TEST_MEILI_PORT:-17700}"

assert_docker_running() {
  if ! command -v docker >/dev/null 2>&1; then
    echo "ERROR: docker CLI not found in PATH." >&2
    exit 1
  fi
  if ! docker info >/dev/null 2>&1; then
    cat >&2 <<'EOF'
ERROR: Docker daemon is not running or unreachable.
This script intentionally fails fast and NEVER auto-starts Docker Desktop.
Options:
  1. Start Docker intentionally before running this script, OR
  2. Run on a Linux test host with Docker already running, OR
  3. Set DATABASE_URL / TEST_DATABASE_URL / TEST_MYSQL_URL to pre-existing test databases.
EOF
    exit 1
  fi
}

compose_down() {
  docker compose -p "${PROJECT_NAME}" -f "${COMPOSE_FILE}" --profile external down -v --remove-orphans >/dev/null 2>&1 || true
}

start_services() {
  local args=(-p "${PROJECT_NAME}" -f "${COMPOSE_FILE}")
  if [[ "${EXTERNAL}" -eq 1 ]]; then
    args+=(--profile external)
  fi
  args+=(up -d --wait)

  echo "[test-e2e-db] Starting ephemeral test services (project=${PROJECT_NAME}, external=${EXTERNAL})..."
  docker compose "${args[@]}"

  # Ensure secondary E2E database exists for Playwright tests (`node tests/e2e/run-e2e.mjs`)
  if [[ "$(docker exec bw-test-pg psql -U postgres -tAc "SELECT 1 FROM pg_database WHERE datname='boardwright_e2e'" 2>/dev/null | tr -d '[:space:]')" != "1" ]]; then
    docker exec bw-test-pg psql -U postgres -c "CREATE DATABASE boardwright_e2e;" >/dev/null
  fi
}

export_test_env() {
  export DATABASE_URL="postgres://postgres:postgres@127.0.0.1:${BW_TEST_PG_PORT}/boardwright_test"
  export TEST_DATABASE_URL="${DATABASE_URL}"
  export E2E_DATABASE_URL="postgres://postgres:postgres@127.0.0.1:${BW_TEST_PG_PORT}/boardwright_e2e"
  export TEST_MYSQL_URL="mysql://root:rootpass@127.0.0.1:${BW_TEST_MYSQL_PORT}/smf_test"
  export BW_REQUIRE_E2E="1"

  if [[ "${EXTERNAL}" -eq 1 ]]; then
    export BW_REQUIRE_EXTERNAL_SERVICES="1"
    export TEST_SMTP_HOST="127.0.0.1"
    export TEST_SMTP_PORT="${BW_TEST_SMTP_PORT}"
    export TEST_MAILPIT_API_URL="http://127.0.0.1:${BW_TEST_MAILPIT_PORT}"
    export TEST_S3_ENDPOINT="http://127.0.0.1:${BW_TEST_S3_PORT}"
    export TEST_S3_BUCKET="bw-test-bucket"
    export TEST_S3_ACCESS_KEY="minioadmin"
    export TEST_S3_SECRET_KEY="minioadmin"
    export TEST_MEILI_URL="http://127.0.0.1:${BW_TEST_MEILI_PORT}"
    export TEST_MEILI_API_KEY="test_meili_master_key_1234"
  fi
}

assert_docker_running

case "${MODE}" in
  down)
    echo "[test-e2e-db] Tearing down ${PROJECT_NAME} services..."
    compose_down
    echo "[test-e2e-db] Done."
    ;;
  clean)
    echo "[test-e2e-db] Tearing down ${PROJECT_NAME} and removing any stale bw-test-* / bw-v* test containers..."
    compose_down
    stale="$(docker ps -a --format '{{.Names}}' | grep -E '^bw-(test-|v[0-9]+-(pg|mysql|e2e)|e2e-)' || true)"
    if [[ -n "${stale}" ]]; then
      echo "[test-e2e-db] Removing stale Boardwright test containers: ${stale//$'\n'/, }"
      # shellcheck disable=SC2086
      docker rm -f ${stale} >/dev/null
    else
      echo "[test-e2e-db] No stale Boardwright test containers found."
    fi
    ;;
  up)
    start_services
    export_test_env
    echo "[test-e2e-db] Services ready:"
    echo "  DATABASE_URL=${DATABASE_URL}"
    echo "  TEST_DATABASE_URL=${TEST_DATABASE_URL}"
    echo "  E2E_DATABASE_URL=${E2E_DATABASE_URL}"
    echo "  TEST_MYSQL_URL=${TEST_MYSQL_URL}"
    echo "Remember to tear down when finished: ./scripts/test-e2e-db.sh down"
    ;;
  run)
    cleanup() {
      echo "[test-e2e-db] Tearing down ephemeral test containers..."
      compose_down
    }
    trap cleanup EXIT INT TERM

    cd "${REPO_ROOT}"
    start_services
    export_test_env

    if [[ $# -eq 0 ]]; then
      if [[ "${EXTERNAL}" -eq 1 ]]; then
        set -- cargo test -p bw-web --test external_services_tests -- --nocapture
      else
        set -- cargo test --workspace
      fi
    fi

    echo "[test-e2e-db] Running: $*"
    "$@"
    ;;
esac
