#!/usr/bin/env bash
set -euo pipefail

# Provision & start the dedicated Docker PostgreSQL 16 server for Anvil Agents prod (`ubuntu-wsl`),
# persist credentials + `ANVIL_DATABASE_URL` into `~/.config/anvil-agents/secrets.env` (0600),
# and optionally migrate all 41 existing SQLite tables and switch prod to PostgreSQL.
#
# Usage:
#   ./scripts/setup-postgres.sh                 # Start Postgres container & configure secrets.env
#   ./scripts/setup-postgres.sh --migrate       # Also stop prod, import all 41 SQLite tables, verify counts, and restart prod on Postgres
#   ./scripts/setup-postgres.sh --port 5432     # Override host loopback port (default: 5432)

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
COMPOSE_FILE="$REPO_ROOT/docker/postgres/docker-compose.yml"
SECRETS_DIR="$HOME/.config/anvil-agents"
SECRETS_FILE="$SECRETS_DIR/secrets.env"
DATA_DIR="$HOME/.local/share/anvil-agentd"
BIN_PATH="$HOME/.local/bin/anvil-agentd"
PG_USER="anvil"
PG_DB="anvil"
PG_PORT="5432"
DO_MIGRATE=0
TRUNCATE_FLAG="--truncate"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --migrate)
      DO_MIGRATE=1
      shift
      ;;
    --no-truncate)
      TRUNCATE_FLAG=""
      shift
      ;;
    --port)
      PG_PORT="${2:-5432}"
      shift 2
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
export DBUS_SESSION_BUS_ADDRESS="${DBUS_SESSION_BUS_ADDRESS:-unix:path=$XDG_RUNTIME_DIR/bus}"

if ! command -v docker >/dev/null 2>&1 || ! docker info >/dev/null 2>&1; then
  MIGRATE_HINT=""
  [[ "$DO_MIGRATE" -eq 1 ]] && MIGRATE_HINT=" --migrate"
  echo "ERROR: Docker is not accessible in this WSL distro yet." >&2
  echo "Enable WSL integration for this distro in Docker Desktop (Settings -> Resources -> WSL Integration), then re-run:" >&2
  echo "  ./scripts/setup-postgres.sh${MIGRATE_HINT}" >&2
  exit 1
fi

mkdir -p "$SECRETS_DIR"
chmod 700 "$SECRETS_DIR"
if [[ ! -f "$SECRETS_FILE" ]]; then
  touch "$SECRETS_FILE"
  chmod 600 "$SECRETS_FILE"
fi

get_secret() {
  grep "^${1}=" "$SECRETS_FILE" | head -n1 | cut -d= -f2- || true
}

upsert_secret() {
  local key="$1"
  local val="$2"
  local tmp="${SECRETS_FILE}.tmp.$$"
  grep -v "^${key}=" "$SECRETS_FILE" > "$tmp" || true
  printf '%s=%s\n' "$key" "$val" >> "$tmp"
  chmod 600 "$tmp"
  mv -f "$tmp" "$SECRETS_FILE"
}

PG_PASS="$(get_secret ANVIL_PG_PASSWORD)"
if [[ -z "$PG_PASS" ]]; then
  PG_PASS="anv_pg_$(openssl rand -hex 24 2>/dev/null || python3 -c 'import secrets; print(secrets.token_hex(24))')"
  upsert_secret "ANVIL_PG_PASSWORD" "$PG_PASS"
fi

upsert_secret "ANVIL_PG_USER" "$PG_USER"
upsert_secret "ANVIL_PG_DB" "$PG_DB"
upsert_secret "ANVIL_PG_PORT" "$PG_PORT"

DB_URL="postgres://${PG_USER}:${PG_PASS}@127.0.0.1:${PG_PORT}/${PG_DB}"

echo "[1/3] Starting Docker PostgreSQL 16 container (127.0.0.1:${PG_PORT}, db=${PG_DB})..."
ANVIL_PG_USER="$PG_USER" \
ANVIL_PG_PASSWORD="$PG_PASS" \
ANVIL_PG_DB="$PG_DB" \
ANVIL_PG_PORT="$PG_PORT" \
  docker compose -f "$COMPOSE_FILE" up -d

check_pg_ready() {
  if command -v pg_isready >/dev/null 2>&1; then
    pg_isready -h 127.0.0.1 -p "$PG_PORT" -U "$PG_USER" -d "$PG_DB" >/dev/null 2>&1 && return 0
  fi
  docker exec anvil-postgres pg_isready -U "$PG_USER" -d "$PG_DB" >/dev/null 2>&1 \
    && python3 -c "import socket, sys; s = socket.create_connection(('127.0.0.1', int(sys.argv[1])), 1); s.close()" "$PG_PORT" >/dev/null 2>&1
}

echo "[2/3] Waiting for PostgreSQL readiness..."
READY=0
for _ in $(seq 1 60); do
  if check_pg_ready; then
    READY=1
    break
  fi
  sleep 0.5
done
if [[ "$READY" -ne 1 ]]; then
  echo "ERROR: PostgreSQL container did not become ready on 127.0.0.1:${PG_PORT}" >&2
  docker logs --tail 30 anvil-postgres >&2 || true
  exit 1
fi
echo "PostgreSQL 16 is ready on 127.0.0.1:${PG_PORT}."

if [[ "$DO_MIGRATE" -eq 1 ]]; then
  if [[ ! -x "$BIN_PATH" ]]; then
    echo "ERROR: $BIN_PATH not found. Run ./scripts/refresh-prod.sh --skip-ui first to install the updated binary." >&2
    exit 1
  fi
  echo "[3/3] Stopping prod services, migrating all 41 SQLite tables to PostgreSQL, and switching prod..."
  systemctl --user stop anvil-viz-server.service anvil-agentd.service >/dev/null 2>&1 || true
  sleep 1

  if ! "$BIN_PATH" migrate-to-postgres \
    --data-dir "$DATA_DIR" \
    --database-url "$DB_URL" \
    $TRUNCATE_FLAG; then
    echo "ERROR: Migration failed; restarting prod services on existing SQLite storage so prod stays available." >&2
    systemctl --user restart anvil-agentd.service anvil-viz-server.service >/dev/null 2>&1 || true
    exit 1
  fi

  # Only persist ANVIL_DATABASE_URL into secrets.env AFTER row-count verification succeeds!
  upsert_secret "ANVIL_DATABASE_URL" "$DB_URL"

  echo "Restarting prod services on PostgreSQL (original SQLite .db files remain untouched as backups)..."
  systemctl --user restart anvil-agentd.service anvil-viz-server.service
  HEALTH_JSON=""
  for _ in $(seq 1 60); do
    HEALTH_JSON="$(curl -fsS --max-time 2 http://127.0.0.1:4180/v1/health 2>/dev/null || true)"
    if [[ -n "$HEALTH_JSON" ]] && python3 -c 'import json,sys; d=json.loads(sys.argv[1]); sys.exit(0 if d.get("ok") is True else 1)' "$HEALTH_JSON" 2>/dev/null; then
      break
    fi
    sleep 0.5
  done
  if [[ -z "$HEALTH_JSON" ]]; then
    echo "ERROR: anvil-agentd did not become healthy after switching to PostgreSQL." >&2
    journalctl --user -u anvil-agentd.service -n 40 --no-pager >&2 || true
    exit 1
  fi
  echo "$HEALTH_JSON" | python3 -m json.tool
  echo ""
  echo "Done! Prod Leader is now running on PostgreSQL 16."
else
  echo "[3/3] Postgres is up and ready. Next, run:"
  echo "  ./scripts/setup-postgres.sh --migrate"
  echo "to copy all 41 SQLite tables (preserving .db backups), verify counts, and switch prod to PostgreSQL."
fi
