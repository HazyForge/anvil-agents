#!/usr/bin/env bash
set -Eeuo pipefail

# Canonical local "prod" (`master`) build, install, and refresh script.
#
# Builds optimized `--release` binaries (`anvil-agentd`, `anvil-viz-server`) and the Studio
# WASM/UI bundle from `master`, backs up the currently installed binaries & UI to `.prev`,
# atomically installs the new artifacts OUTSIDE `target/` so dev work never disrupts the
# running instance, pins persisted storage cleanly, restarts the systemd services WITHOUT
# wiping persisted state (unless `--fresh-start` is explicitly passed), verifies health,
# and automatically rolls back to `.prev` if health checks fail.
#
# Self-restart safety:
#   When invoked from inside `anvil-agentd.service`'s systemd cgroup (e.g. by an Anvil
#   builder developing `anvil-agents` itself), or when `--detached` is passed, steps 1-2
#   (UI/WASM + cargo release build) run synchronously so build errors fail fast without
#   touching prod, and steps 3-6 (backup, swap, restart, health-check/rollback, peer sync)
#   are handed off to a transient `systemd-run --user` unit (`anvil-prod-refresh.service`)
#   outside `anvil-agentd.service`'s cgroup after a short grace delay.
#
# Usage:
#   ./scripts/refresh-prod.sh [options]
#
# Options:
#   --skip-ui            Skip rebuilding/swapping the Studio WASM + UI bundle
#   --fresh-start        Reset runtime state via Leader ResetRuntime RPC after startup
#   --allow-branch       Allow refreshing from a non-`master` git branch
#   --bind-host HOST     Bind host for HTTP/WS & Studio (default: 0.0.0.0)
#   --advertise URL      Explicit leader URL advertised to peers (or ANVIL_ADVERTISE_URL)
#   --loopback-only      Bind strictly to 127.0.0.1
#   --detached           Hand off swap+restart to a transient systemd user unit
#   --no-detach          Force inline swap+restart even inside anvil-agentd.service cgroup
#   --delay SECS         Grace delay before detached swap+restart (default: 4 when detached)
#   --apply-only         Internal: skip builds and apply already-built artifacts
#   --rollback           Restore `.prev` binaries & UI, restart services, and verify health

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SKIP_UI=0
FRESH_START=0
ALLOW_BRANCH=0
BIND_HOST="0.0.0.0"
ADVERTISE_URL="${ANVIL_ADVERTISE_URL:-}"
DETACH_MODE="auto" # auto | force | never
DETACH_DELAY=""
APPLY_ONLY=0
ROLLBACK_ONLY=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-ui)
      SKIP_UI=1
      shift
      ;;
    --fresh-start)
      FRESH_START=1
      shift
      ;;
    --allow-branch)
      ALLOW_BRANCH=1
      shift
      ;;
    --bind-host)
      BIND_HOST="${2:-0.0.0.0}"
      shift 2
      ;;
    --advertise)
      ADVERTISE_URL="${2:-}"
      shift 2
      ;;
    --loopback-only)
      BIND_HOST="127.0.0.1"
      shift
      ;;
    --detached)
      DETACH_MODE="force"
      shift
      ;;
    --no-detach)
      DETACH_MODE="never"
      shift
      ;;
    --delay)
      DETACH_DELAY="${2:-0}"
      shift 2
      ;;
    --apply-only)
      APPLY_ONLY=1
      shift
      ;;
    --rollback)
      ROLLBACK_ONLY=1
      shift
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
export DBUS_SESSION_BUS_ADDRESS="${DBUS_SESSION_BUS_ADDRESS:-unix:path=$XDG_RUNTIME_DIR/bus}"

cd "$REPO_ROOT"

BIN_DIR="$HOME/.local/bin"
DATA_DIR="$HOME/.local/share/anvil-agentd"
VIZ_DATA_DIR="$HOME/.local/share/anvil-viz"
VIZ_RECORDINGS_DIR="$VIZ_DATA_DIR/recordings"
VIZ_ARCHIVES_DIR="$VIZ_DATA_DIR/archives"
PROD_UI_DIR="$HOME/.local/share/anvil-agents/prod/ui"
PROD_UI_PREV="${PROD_UI_DIR}.prev"
STAGE_DIR="/mnt/wsl/anvil-stage"
SYSTEMD_USER_DIR="$HOME/.config/systemd/user"
SECRETS_DIR="$HOME/.config/anvil-agents"
SECRETS_FILE="$SECRETS_DIR/secrets.env"
REFRESH_LOG="$DATA_DIR/last-prod-refresh.log"
REFRESH_UNIT="anvil-prod-refresh.service"

mkdir -p "$BIN_DIR" "$DATA_DIR" "$VIZ_RECORDINGS_DIR" "$VIZ_ARCHIVES_DIR" "$(dirname "$PROD_UI_DIR")" "$SYSTEMD_USER_DIR" "$SECRETS_DIR"
chmod 700 "$SECRETS_DIR"

in_anvil_agentd_cgroup() {
  [[ -r /proc/self/cgroup ]] && grep -q 'anvil-agentd\.service' /proc/self/cgroup
}

should_detach() {
  if [[ "$DETACH_MODE" == "never" ]]; then
    return 1
  fi
  if [[ "$DETACH_MODE" == "force" ]]; then
    return 0
  fi
  in_anvil_agentd_cgroup
}

stage_binary_for_wsl_peers() {
  if [[ -d "/mnt/wsl" && -w "/mnt/wsl" ]]; then
    mkdir -p "$STAGE_DIR"
    install -m 0755 "$BIN_DIR/anvil-agentd" "$STAGE_DIR/anvil-agentd.new"
    mv -f "$STAGE_DIR/anvil-agentd.new" "$STAGE_DIR/anvil-agentd"
    install -m 0755 "$REPO_ROOT/scripts/setup-archlinux-peer.sh" "$STAGE_DIR/setup-archlinux-peer.sh"
  fi
}

stop_prod_services() {
  systemctl --user stop anvil-viz-server.service anvil-agentd.service >/dev/null 2>&1 || true
  if [[ -f "$DATA_DIR/anvil-agentd.pid" ]]; then
    STRAY_PID="$(tr -d '[:space:]' < "$DATA_DIR/anvil-agentd.pid" || true)"
    if [[ "$STRAY_PID" =~ ^[0-9]+$ ]] && (( STRAY_PID > 1 )) && kill -0 "$STRAY_PID" 2>/dev/null; then
      kill -TERM "$STRAY_PID" 2>/dev/null || true
      for _ in $(seq 1 20); do
        kill -0 "$STRAY_PID" 2>/dev/null || break
        sleep 0.15
      done
    fi
  fi
  pkill -TERM -f "^$BIN_DIR/anvil-viz-server(\$| )" 2>/dev/null || true
  pkill -TERM -f "^$BIN_DIR/anvil-agentd run " 2>/dev/null || true
  sleep 0.4
}

resolve_docker_cmd() {
  if command -v docker >/dev/null 2>&1 && timeout 5 docker info >/dev/null 2>&1; then
    echo "linux:$(command -v docker)"
  elif [[ -x "/Docker/host/bin/docker.exe" ]] && timeout 8 /Docker/host/bin/docker.exe info </dev/null >/dev/null 2>&1; then
    echo "win:/Docker/host/bin/docker.exe"
  elif command -v docker.exe >/dev/null 2>&1 && timeout 8 docker.exe info </dev/null >/dev/null 2>&1; then
    echo "win:$(command -v docker.exe)"
  else
    echo ""
  fi
}

pg_url_is_ready() {
  local db_url="$1"
  if command -v pg_isready >/dev/null 2>&1 && pg_isready -d "$db_url" >/dev/null 2>&1; then
    return 0
  fi
  python3 -c '
import socket, sys, urllib.parse
u = urllib.parse.urlparse(sys.argv[1])
host = u.hostname or "127.0.0.1"
port = u.port or 5432
s = socket.create_connection((host, port), 1.0)
s.close()
' "$db_url" >/dev/null 2>&1
}

ensure_postgres_ready_if_configured() {
  local db_url=""
  db_url="$(grep '^ANVIL_DATABASE_URL=' "$SECRETS_FILE" 2>/dev/null | head -n1 | cut -d= -f2- || true)"
  if [[ -z "$db_url" ]]; then
    return 0
  fi
  echo "Detected ANVIL_DATABASE_URL in $SECRETS_FILE — verifying PostgreSQL readiness..."
  if pg_url_is_ready "$db_url"; then
    return 0
  fi
  local docker_spec=""
  docker_spec="$(resolve_docker_cmd)"
  if [[ -n "$docker_spec" && -f "$REPO_ROOT/docker/postgres/docker-compose.yml" ]]; then
    local docker_mode="${docker_spec%%:*}"
    local docker_bin="${docker_spec#*:}"
    echo "Starting Docker PostgreSQL container via docker/postgres/docker-compose.yml..."
    set -a
    # shellcheck disable=SC1090
    source "$SECRETS_FILE"
    set +a
    if [[ "$docker_mode" == "win" ]]; then
      WSLENV="${WSLENV:+$WSLENV:}ANVIL_PG_USER:ANVIL_PG_PASSWORD:ANVIL_PG_DB:ANVIL_PG_PORT" \
        "$docker_bin" compose -f "$(wslpath -w "$REPO_ROOT/docker/postgres/docker-compose.yml")" up -d </dev/null >/dev/null
    else
      "$docker_bin" compose -f "$REPO_ROOT/docker/postgres/docker-compose.yml" up -d >/dev/null
    fi
    for _ in $(seq 1 40); do
      if pg_url_is_ready "$db_url"; then
        return 0
      fi
      sleep 0.5
    done
  fi
  echo "ERROR: ANVIL_DATABASE_URL is configured in $SECRETS_FILE, but PostgreSQL is not reachable." >&2
  echo "Start Postgres (e.g. ./scripts/setup-postgres.sh) or remove ANVIL_DATABASE_URL to fall back to SQLite." >&2
  return 1
}

restart_prod_services() {
  stop_prod_services
  systemctl --user daemon-reload
  systemctl --user enable anvil-agentd.service anvil-viz-server.service >/dev/null 2>&1 || true
  systemctl --user restart anvil-agentd.service anvil-viz-server.service
}

# Verify both services are active, /v1/health reports ok=true with an active non-reconciling
# cluster role (leader or follower), /api/state is healthy, and both stay up past a brief stability check.
verify_prod_health() {
  local health_json=""
  local ready=0
  for _ in $(seq 1 160); do
    if systemctl --user is-active --quiet anvil-agentd.service \
       && systemctl --user is-active --quiet anvil-viz-server.service; then
      health_json="$(curl -fsS --max-time 2 http://127.0.0.1:4180/v1/health 2>/dev/null || true)"
      if [[ -n "$health_json" ]] \
         && curl -fsS --max-time 5 http://127.0.0.1:4177/api/state >/dev/null 2>&1; then
        if python3 -c '
import json, sys
d = json.loads(sys.argv[1])
role = (d.get("role") or {}).get("role")
health = d.get("cluster_health")
sys.exit(0 if d.get("ok") is True and role in ("leader", "follower") and health != "reconciling" else 1)
' "$health_json" 2>/dev/null; then
          ready=1
          break
        fi
      fi
    fi
    sleep 0.25
  done

  if [[ "$ready" -ne 1 ]]; then
    return 1
  fi

  # Brief stability re-check to catch immediate post-startup crashes.
  sleep 1
  systemctl --user is-active --quiet anvil-agentd.service \
    && systemctl --user is-active --quiet anvil-viz-server.service \
    && curl -fsS --max-time 2 http://127.0.0.1:4180/v1/health >/dev/null 2>&1 \
    && curl -fsS --max-time 5 http://127.0.0.1:4177/api/state >/dev/null 2>&1
}

restore_prev_artifacts() {
  local restore_ui="${1:-1}"
  if [[ ! -x "$BIN_DIR/anvil-agentd.prev" || ! -x "$BIN_DIR/anvil-viz-server.prev" ]]; then
    echo "ERROR: Cannot roll back — missing .prev backup binaries in $BIN_DIR." >&2
    return 1
  fi

  install -m 0755 "$BIN_DIR/anvil-agentd.prev" "$BIN_DIR/anvil-agentd.rollback.$$"
  mv -f "$BIN_DIR/anvil-agentd.rollback.$$" "$BIN_DIR/anvil-agentd"

  install -m 0755 "$BIN_DIR/anvil-viz-server.prev" "$BIN_DIR/anvil-viz-server.rollback.$$"
  mv -f "$BIN_DIR/anvil-viz-server.rollback.$$" "$BIN_DIR/anvil-viz-server"

  if [[ "$restore_ui" -eq 1 && -d "$PROD_UI_PREV" ]]; then
    local ui_tmp="${PROD_UI_DIR}.rollback.$$"
    local ui_bad="${PROD_UI_DIR}.bad.$$"
    rm -rf "$ui_tmp" "$ui_bad"
    cp -a "$PROD_UI_PREV" "$ui_tmp"
    if [[ -d "$PROD_UI_DIR" ]]; then
      mv "$PROD_UI_DIR" "$ui_bad"
    fi
    mv "$ui_tmp" "$PROD_UI_DIR"
    rm -rf "$ui_bad"
  fi

  stage_binary_for_wsl_peers
}

ARCH_REFRESHED=0
refresh_archlinux_peer() {
  ARCH_REFRESHED=0
  # Guard: only refresh the archlinux worker peer after ubuntu-wsl is confirmed as the healthy Leader.
  local leader_health=""
  leader_health="$(curl -fsS --max-time 2 http://127.0.0.1:4180/v1/health 2>/dev/null || true)"
  if ! python3 -c '
import json, sys
d = json.loads(sys.argv[1])
role = (d.get("role") or {}).get("role")
sys.exit(0 if d.get("ok") is True and role == "leader" and d.get("cluster_health") != "reconciling" else 1)
' "$leader_health" 2>/dev/null; then
    echo "WARNING: Skipping archlinux peer refresh because ubuntu-wsl (:4180) is not a healthy leader." >&2
    return 0
  fi
  local cluster_token_val=""
  cluster_token_val="$(grep '^ANVIL_CLUSTER_TOKEN=' "$SECRETS_FILE" | head -n1 | cut -d= -f2- || true)"
  if [[ -n "$cluster_token_val" && -d "$STAGE_DIR" ]]; then
    umask 077
    printf 'ANVIL_CLUSTER_TOKEN=%s\n' "$cluster_token_val" > "$STAGE_DIR/cluster-secrets.env"
  fi
  if /mnt/c/Windows/System32/wsl.exe -l -q >/dev/null 2>&1; then
    local arch_flags="--binary $STAGE_DIR/anvil-agentd --leader http://127.0.0.1:4180 --advertise http://127.0.0.1:4181 --worker-only"
    if [[ "$FRESH_START" -eq 1 ]]; then
      arch_flags="$arch_flags --fresh-start"
    fi
    if timeout 30 /mnt/c/Windows/System32/wsl.exe -d archlinux --cd /root -- bash "$STAGE_DIR/setup-archlinux-peer.sh" $arch_flags < /dev/null; then
      ARCH_REFRESHED=1
      # Wait briefly for archlinux worker announce + heartbeat registration on Leader.
      for _ in $(seq 1 20); do
        if curl -fsS --max-time 2 http://127.0.0.1:4180/v1/cluster 2>/dev/null | python3 -c '
import json, sys
c = json.load(sys.stdin)
ok = any(p.get("label") == "archlinux" and p.get("online") is True for p in c.get("peers", []))
sys.exit(0 if ok else 1)
' 2>/dev/null; then
          break
        fi
        sleep 0.25
      done
    fi
  fi
}

spawn_detached_apply() {
  local mode_label="$1"
  local commit_short="$2"
  local delay_secs="${DETACH_DELAY:-4}"

  if ! [[ "$delay_secs" =~ ^[0-9]+$ ]]; then
    echo "Invalid --delay value: $delay_secs (expected non-negative integer)" >&2
    exit 2
  fi

  if systemctl --user is-active --quiet "$REFRESH_UNIT" 2>/dev/null; then
    echo "Refusing to start detached refresh: $REFRESH_UNIT is already running. Check $REFRESH_LOG." >&2
    exit 1
  fi
  systemctl --user reset-failed "$REFRESH_UNIT" >/dev/null 2>&1 || true

  local passthrough=(--apply-only --no-detach --delay "$delay_secs" --bind-host "$BIND_HOST")
  [[ "$SKIP_UI" -eq 1 ]] && passthrough+=(--skip-ui)
  [[ "$FRESH_START" -eq 1 ]] && passthrough+=(--fresh-start)
  [[ "$ALLOW_BRANCH" -eq 1 ]] && passthrough+=(--allow-branch)
  [[ "$ROLLBACK_ONLY" -eq 1 ]] && passthrough+=(--rollback)

  {
    echo "=== Anvil Agents Detached Prod Refresh ==="
    echo "Timestamp: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
    echo "Mode:      $mode_label"
    echo "Commit:    $commit_short"
    echo "Delay:     ${delay_secs}s"
    echo "Unit:      $REFRESH_UNIT"
    echo ""
  } > "$REFRESH_LOG"

  systemd-run --user \
    --unit="${REFRESH_UNIT%.service}" \
    --collect \
    --description="Anvil Agents Detached Prod Refresh ($mode_label · $commit_short)" \
    --property="Type=simple" \
    --property="StandardOutput=append:$REFRESH_LOG" \
    --property="StandardError=append:$REFRESH_LOG" \
    -- \
    "$REPO_ROOT/scripts/refresh-prod.sh" "${passthrough[@]}" >/dev/null

  echo ""
  echo "=== DETACHED PROD REFRESH SCHEDULED ==="
  echo "  Mode:        $mode_label"
  echo "  Commit:      $commit_short"
  echo "  Unit:        $REFRESH_UNIT (outside anvil-agentd.service cgroup)"
  echo "  Grace delay: ${delay_secs}s (allows active builder turn to finish cleanly)"
  echo "  Safety:      .prev backup + automatic health-check rollback enabled"
  echo "  Log file:    $REFRESH_LOG"
}

COMMIT_SHORT="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"

# --- Manual rollback path (`--rollback`) ---
if [[ "$ROLLBACK_ONLY" -eq 1 ]]; then
  if should_detach; then
    spawn_detached_apply "rollback" "$COMMIT_SHORT"
    exit 0
  fi

  if [[ -n "$DETACH_DELAY" && "$DETACH_DELAY" =~ ^[0-9]+$ && "$DETACH_DELAY" -gt 0 ]]; then
    echo "Waiting ${DETACH_DELAY}s grace delay before rollback..."
    sleep "$DETACH_DELAY"
  fi

  echo "[1/3] Restoring .prev prod binaries and UI bundle..."
  restore_prev_artifacts 1

  echo "[2/3] Restarting prod systemd user services and verifying health..."
  ensure_postgres_ready_if_configured
  restart_prod_services
  if ! verify_prod_health; then
    echo "ERROR: Prod services failed health check even after rollback!" >&2
    journalctl --user -u anvil-agentd.service -u anvil-viz-server.service -n 30 --no-pager >&2 || true
    exit 1
  fi

  echo "[3/3] Refreshing archlinux peer with rolled-back binary..."
  refresh_archlinux_peer
  echo "Rollback succeeded and prod is healthy (archlinux_refreshed=$ARCH_REFRESHED)."
  exit 0
fi

# --- Standard build + refresh path ---
CURRENT_BRANCH="$(git rev-parse --abbrev-ref HEAD)"
if [[ "$CURRENT_BRANCH" != "master" && "$ALLOW_BRANCH" -ne 1 ]]; then
  echo "Refusing to refresh prod from branch '$CURRENT_BRANCH' (expected 'master'). Pass --allow-branch to override." >&2
  exit 1
fi

# ANV-04: Ensure strong cluster & admin tokens exist in 0600 secrets.env so remote administration
# and peer-to-peer RPCs are always authenticated.
if [[ ! -f "$SECRETS_FILE" ]]; then
  touch "$SECRETS_FILE"
  chmod 600 "$SECRETS_FILE"
fi
if ! grep -q '^ANVIL_CLUSTER_TOKEN=' "$SECRETS_FILE"; then
  echo "ANVIL_CLUSTER_TOKEN=anv_cluster_$(openssl rand -hex 24 2>/dev/null || python3 -c 'import secrets; print(secrets.token_hex(24))')" >> "$SECRETS_FILE"
fi
if ! grep -q '^ANVIL_ADMIN_TOKEN=' "$SECRETS_FILE"; then
  echo "ANVIL_ADMIN_TOKEN=anv_admin_$(openssl rand -hex 24 2>/dev/null || python3 -c 'import secrets; print(secrets.token_hex(24))')" >> "$SECRETS_FILE"
fi
chmod 600 "$SECRETS_FILE"

if [[ "$APPLY_ONLY" -eq 0 ]]; then
  if [[ "$SKIP_UI" -eq 0 ]]; then
    echo "[1/6] Building Studio WASM + production UI bundle..."
    (cd "$REPO_ROOT/apps/excalidraw-bridge" && npm run build:wasm && npm run build)
  else
    echo "[1/6] Skipping Studio UI/WASM build (--skip-ui)."
  fi

  echo "[2/6] Building optimized --release binaries (anvil-agentd, anvil-viz-server)..."
  cargo build --release --bin anvil-agentd --bin anvil-viz-server
fi

if [[ ! -x "$REPO_ROOT/target/release/anvil-agentd" || ! -x "$REPO_ROOT/target/release/anvil-viz-server" ]]; then
  echo "ERROR: Release binaries missing under $REPO_ROOT/target/release — run without --apply-only first." >&2
  exit 1
fi

if should_detach; then
  spawn_detached_apply "refresh" "$COMMIT_SHORT"
  exit 0
fi

if [[ -n "$DETACH_DELAY" && "$DETACH_DELAY" =~ ^[0-9]+$ && "$DETACH_DELAY" -gt 0 ]]; then
  echo "Waiting ${DETACH_DELAY}s grace delay before swapping & restarting prod..."
  sleep "$DETACH_DELAY"
fi

# C8: Verify PostgreSQL availability BEFORE replacing live binaries or UI artifacts so an
# unreachable DB aborts cleanly without leaving new binaries on disk alongside an old runtime.
ensure_postgres_ready_if_configured

HAS_PREV_BINS=0
UI_SWAPPED=0
SWAP_IN_PROGRESS=0
ROLLBACK_TRAP_ACTIVE=0

refresh_err_rollback_trap() {
  local exit_code="$?"
  trap - ERR
  if [[ "$SWAP_IN_PROGRESS" -eq 1 && "$ROLLBACK_TRAP_ACTIVE" -eq 0 ]]; then
    ROLLBACK_TRAP_ACTIVE=1
    echo "ERROR: Prod refresh failed mid-swap (exit=$exit_code)." >&2
    if [[ "$HAS_PREV_BINS" -eq 1 ]]; then
      echo "AUTOMATIC ERR ROLLBACK: Restoring previous known-good .prev binaries & UI..." >&2
      restore_prev_artifacts "$UI_SWAPPED" || true
      restart_prod_services || true
    fi
  fi
  exit "$exit_code"
}
trap refresh_err_rollback_trap ERR

echo "[3/6] Backing up .prev artifacts and atomically installing release binaries & UI bundle..."
if [[ -x "$BIN_DIR/anvil-agentd" && -x "$BIN_DIR/anvil-viz-server" ]]; then
  install -m 0755 "$BIN_DIR/anvil-agentd" "$BIN_DIR/anvil-agentd.prev.new"
  mv -f "$BIN_DIR/anvil-agentd.prev.new" "$BIN_DIR/anvil-agentd.prev"
  install -m 0755 "$BIN_DIR/anvil-viz-server" "$BIN_DIR/anvil-viz-server.prev.new"
  mv -f "$BIN_DIR/anvil-viz-server.prev.new" "$BIN_DIR/anvil-viz-server.prev"
  HAS_PREV_BINS=1
fi

SWAP_IN_PROGRESS=1

install -m 0755 "$REPO_ROOT/target/release/anvil-agentd" "$BIN_DIR/anvil-agentd.new"
mv -f "$BIN_DIR/anvil-agentd.new" "$BIN_DIR/anvil-agentd"

install -m 0755 "$REPO_ROOT/target/release/anvil-viz-server" "$BIN_DIR/anvil-viz-server.new"
mv -f "$BIN_DIR/anvil-viz-server.new" "$BIN_DIR/anvil-viz-server"

if [[ "$SKIP_UI" -eq 0 && -d "$REPO_ROOT/apps/excalidraw-bridge/dist" ]]; then
  UI_TMP="${PROD_UI_DIR}.new.$$"
  UI_OLD="${PROD_UI_DIR}.old.$$"
  UI_PREV_TMP="${PROD_UI_PREV}.new.$$"
  rm -rf "$UI_TMP" "$UI_OLD" "$UI_PREV_TMP"
  cp -a "$REPO_ROOT/apps/excalidraw-bridge/dist" "$UI_TMP"
  if [[ -d "$PROD_UI_DIR" ]]; then
    cp -a "$PROD_UI_DIR" "$UI_PREV_TMP"
    rm -rf "$PROD_UI_PREV"
    mv "$UI_PREV_TMP" "$PROD_UI_PREV"
    mv "$PROD_UI_DIR" "$UI_OLD"
  fi
  mv "$UI_TMP" "$PROD_UI_DIR"
  rm -rf "$UI_OLD"
  UI_SWAPPED=1
fi

stage_binary_for_wsl_peers

resolve_advertise_url() {
  if [[ -n "$ADVERTISE_URL" ]]; then
    echo "$ADVERTISE_URL"
    return 0
  fi
  if [[ "$BIND_HOST" == "0.0.0.0" || "$BIND_HOST" == "::" ]]; then
    local detected_ip=""
    detected_ip="$(ip -4 route get 1.1.1.1 2>/dev/null | awk '{for(i=1;i<=NF;i++) if($i=="src"){print $(i+1); exit}}' || true)"
    if [[ -z "$detected_ip" ]]; then
      detected_ip="$(hostname -I 2>/dev/null | tr ' ' '\n' | awk '$1 ~ /^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$/ && $1 !~ /^127\./ {print $1; exit}' || true)"
    fi
    if [[ -n "$detected_ip" ]]; then
      echo "http://${detected_ip}:4180"
    else
      echo "http://127.0.0.1:4180"
    fi
    return 0
  fi
  echo "http://${BIND_HOST}:4180"
}

ADVERTISE_URL="$(resolve_advertise_url)"

# Resolve reliable toolchain PATH for systemd so builder harnesses & build tools always resolve.
NODE_BIN_DIR="$(dirname "$(command -v node 2>/dev/null || echo /usr/bin/node)")"
SERVICE_PATH="$HOME/.local/bin:$HOME/.gemini/bin:$HOME/.cargo/bin:$HOME/.local/share/pnpm:$NODE_BIN_DIR:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"

echo "[4/6] Writing persistent prod systemd user units (data=$DATA_DIR, ui=$PROD_UI_DIR)..."
cat > "$SYSTEMD_USER_DIR/anvil-agentd.service" <<EOF
[Unit]
Description=Anvil Agents Leader Daemon (prod/master · ubuntu-wsl)
After=network-online.target anvil-netbird.service
Wants=anvil-netbird.service

[Service]
Type=simple
WorkingDirectory=$DATA_DIR
Environment=PATH=$SERVICE_PATH
EnvironmentFile=-$HOME/.config/anvil-agents/secrets.env
ExecStart=$BIN_DIR/anvil-agentd run --data-dir $DATA_DIR --http-bind ${BIND_HOST}:4180 --advertise ${ADVERTISE_URL} --node-label ubuntu-wsl --mesh static --failover auto --auth-mode paired
Restart=always
RestartSec=2

[Install]
WantedBy=default.target
EOF

cat > "$SYSTEMD_USER_DIR/anvil-viz-server.service" <<EOF
[Unit]
Description=Anvil Agents Live Iso & Studio Server (prod/master · :4177)
After=anvil-agentd.service
Wants=anvil-agentd.service

[Service]
Type=simple
WorkingDirectory=$VIZ_DATA_DIR
Environment=PATH=$SERVICE_PATH
EnvironmentFile=-$HOME/.config/anvil-agents/secrets.env
Environment=ANVIL_DAEMON_SOCKET=%t/anvil-agentd/daemon.sock
Environment=ANVIL_VIZ_HOST=${BIND_HOST}
Environment=ANVIL_VIZ_PORT=4177
Environment=ANVIL_VIZ_RECORDINGS_DIR=$VIZ_RECORDINGS_DIR
Environment=ANVIL_VIZ_ARCHIVES_DIR=$VIZ_ARCHIVES_DIR
Environment=ANVIL_VIZ_STATIC_DIR=$PROD_UI_DIR
ExecStartPre=/bin/sh -c 'for i in \$(seq 1 200); do [ -S %t/anvil-agentd/daemon.sock ] && exit 0; sleep 0.2; done; exit 1'
ExecStart=$BIN_DIR/anvil-viz-server
Restart=always
RestartSec=2

[Install]
WantedBy=default.target
EOF

echo "[5/6] Reloading and restarting prod systemd user services (preserving persisted storage)..."
restart_prod_services

if ! verify_prod_health; then
  SWAP_IN_PROGRESS=0
  trap - ERR
  echo "ERROR: New prod build (commit $COMMIT_SHORT) failed health verification!" >&2
  echo "--- Recent service journal ---" >&2
  journalctl --user -u anvil-agentd.service -u anvil-viz-server.service -n 30 --no-pager >&2 || true
  if [[ "$HAS_PREV_BINS" -eq 1 ]]; then
    echo "AUTOMATIC ROLLBACK: Restoring previous known-good .prev binaries & UI..." >&2
    restore_prev_artifacts "$UI_SWAPPED"
    restart_prod_services
    if verify_prod_health; then
      echo "AUTOMATIC ROLLBACK SUCCEEDED: Prod recovered on .prev binaries." >&2
    else
      echo "CRITICAL: Prod still unhealthy after automatic rollback!" >&2
    fi
  fi
  exit 1
fi

SWAP_IN_PROGRESS=0
trap - ERR

if [[ "$FRESH_START" -eq 1 ]]; then
  echo "Applying --fresh-start via Leader ResetRuntime RPC (preserving node.json, paired devices, and peers)..."
  curl -fsS -X POST http://127.0.0.1:4177/api/reset >/dev/null
fi

echo "[6/6] Checking archlinux peer refresh..."
refresh_archlinux_peer

STORAGE_MODE="SQLite ($DATA_DIR)"
if grep -q '^ANVIL_DATABASE_URL=.' "$SECRETS_FILE" 2>/dev/null; then
  STORAGE_MODE="PostgreSQL (ANVIL_DATABASE_URL in $SECRETS_FILE)"
fi

echo ""
echo "=== PROD INSTANCE STATUS (commit $COMMIT_SHORT) ==="
echo "  Leader binary:  $BIN_DIR/anvil-agentd (release, backup: .prev)"
echo "  Viz binary:     $BIN_DIR/anvil-viz-server (release, backup: .prev)"
echo "  Studio UI:      $PROD_UI_DIR"
echo "  Storage:        $STORAGE_MODE"
echo "  Leader data:    $DATA_DIR (persisted)"
echo "  Recordings:     $VIZ_RECORDINGS_DIR (persisted)"
echo "  Event Archives: $VIZ_ARCHIVES_DIR (persisted)"
echo "  Studio URL:     http://127.0.0.1:4177/ (bind=${BIND_HOST}:4177, remote auth required)"
echo "  Daemon HTTP:    http://127.0.0.1:4180 (bind=${BIND_HOST}:4180, advertise=${ADVERTISE_URL}, auth_mode=paired)"
echo ""
curl -sS http://127.0.0.1:4180/v1/cluster | python3 -m json.tool 2>/dev/null || curl -sS http://127.0.0.1:4180/v1/cluster
echo ""
if [[ "$ARCH_REFRESHED" -eq 0 ]]; then
  echo "NOTE: WSLInterop is unavailable in this shell; staged release binary is ready at $STAGE_DIR/anvil-agentd."
  echo "To refresh archlinux peer (preserving /var/lib/anvil-agentd), run in Windows PowerShell:"
  echo "  wsl -d archlinux -- bash $STAGE_DIR/setup-archlinux-peer.sh --binary $STAGE_DIR/anvil-agentd"
fi
