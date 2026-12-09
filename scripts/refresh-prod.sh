#!/usr/bin/env bash
set -euo pipefail

# Canonical local "prod" (`master`) build, install, and refresh script.
#
# Builds optimized `--release` binaries (`anvil-agentd`, `anvil-viz-server`) and the Studio
# WASM/UI bundle from `master`, atomically installs them OUTSIDE `target/` so dev work never
# disrupts the running instance, pins persisted storage cleanly, and restarts the systemd services
# WITHOUT wiping persisted state (unless `--fresh-start` is explicitly passed).
#
# Usage:
#   ./scripts/refresh-prod.sh [--skip-ui] [--fresh-start] [--allow-branch] [--leader-ip 10.0.0.83]

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SKIP_UI=0
FRESH_START=0
ALLOW_BRANCH=0
LEADER_IP="10.0.0.83"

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
    --leader-ip)
      LEADER_IP="${2:-}"
      shift 2
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

cd "$REPO_ROOT"

CURRENT_BRANCH="$(git rev-parse --abbrev-ref HEAD)"
if [[ "$CURRENT_BRANCH" != "master" && "$ALLOW_BRANCH" -ne 1 ]]; then
  echo "Refusing to refresh prod from branch '$CURRENT_BRANCH' (expected 'master'). Pass --allow-branch to override." >&2
  exit 1
fi

BIN_DIR="$HOME/.local/bin"
DATA_DIR="$HOME/.local/share/anvil-agentd"
VIZ_DATA_DIR="$HOME/.local/share/anvil-viz"
VIZ_RECORDINGS_DIR="$VIZ_DATA_DIR/recordings"
PROD_UI_DIR="$HOME/.local/share/anvil-agents/prod/ui"
STAGE_DIR="/mnt/wsl/anvil-stage"
SYSTEMD_USER_DIR="$HOME/.config/systemd/user"

mkdir -p "$BIN_DIR" "$DATA_DIR" "$VIZ_RECORDINGS_DIR" "$(dirname "$PROD_UI_DIR")" "$SYSTEMD_USER_DIR"

if [[ "$SKIP_UI" -eq 0 ]]; then
  echo "[1/6] Building Studio WASM + production UI bundle..."
  (cd "$REPO_ROOT/apps/excalidraw-bridge" && npm run build:wasm && npm run build)
else
  echo "[1/6] Skipping Studio UI/WASM build (--skip-ui)."
fi

echo "[2/6] Building optimized --release binaries (anvil-agentd, anvil-viz-server)..."
cargo build --release --bin anvil-agentd --bin anvil-viz-server

echo "[3/6] Atomically installing release binaries & immutable UI bundle..."
install -m 0755 "$REPO_ROOT/target/release/anvil-agentd" "$BIN_DIR/anvil-agentd.new"
mv -f "$BIN_DIR/anvil-agentd.new" "$BIN_DIR/anvil-agentd"

install -m 0755 "$REPO_ROOT/target/release/anvil-viz-server" "$BIN_DIR/anvil-viz-server.new"
mv -f "$BIN_DIR/anvil-viz-server.new" "$BIN_DIR/anvil-viz-server"

if [[ -d "$REPO_ROOT/apps/excalidraw-bridge/dist" ]]; then
  UI_TMP="${PROD_UI_DIR}.new.$$"
  UI_OLD="${PROD_UI_DIR}.old.$$"
  rm -rf "$UI_TMP" "$UI_OLD"
  cp -a "$REPO_ROOT/apps/excalidraw-bridge/dist" "$UI_TMP"
  if [[ -d "$PROD_UI_DIR" ]]; then
    mv "$PROD_UI_DIR" "$UI_OLD"
  fi
  mv "$UI_TMP" "$PROD_UI_DIR"
  rm -rf "$UI_OLD"
fi

# Stage the release binary + Arch peer setup script in cross-distro /mnt/wsl/anvil-stage
if [[ -d "/mnt/wsl" && -w "/mnt/wsl" ]]; then
  mkdir -p "$STAGE_DIR"
  install -m 0755 "$BIN_DIR/anvil-agentd" "$STAGE_DIR/anvil-agentd.new"
  mv -f "$STAGE_DIR/anvil-agentd.new" "$STAGE_DIR/anvil-agentd"
  install -m 0755 "$REPO_ROOT/scripts/setup-archlinux-peer.sh" "$STAGE_DIR/setup-archlinux-peer.sh"
fi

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
ExecStart=$BIN_DIR/anvil-agentd run --data-dir $DATA_DIR --http-bind 0.0.0.0:4180 --advertise http://${LEADER_IP}:4180 --node-label ubuntu-wsl --mesh static --failover availability --auth-mode local --peer http://${LEADER_IP}:4181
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
Environment=ANVIL_VIZ_HOST=0.0.0.0
Environment=ANVIL_VIZ_PORT=4177
Environment=ANVIL_VIZ_RECORDINGS_DIR=$VIZ_RECORDINGS_DIR
Environment=ANVIL_VIZ_STATIC_DIR=$PROD_UI_DIR
ExecStartPre=/bin/sh -c 'for i in \$(seq 1 40); do [ -S %t/anvil-agentd/daemon.sock ] && exit 0; sleep 0.2; done; exit 1'
ExecStart=$BIN_DIR/anvil-viz-server
Restart=always
RestartSec=2

[Install]
WantedBy=default.target
EOF

echo "[5/6] Reloading and restarting prod systemd user services (preserving persisted storage)..."
systemctl --user daemon-reload
systemctl --user enable anvil-agentd.service anvil-viz-server.service >/dev/null 2>&1 || true
systemctl --user restart anvil-agentd.service anvil-viz-server.service

for _ in $(seq 1 40); do
  if curl -fsS http://127.0.0.1:4180/v1/health >/dev/null 2>&1 \
     && curl -fsS http://127.0.0.1:4177/api/state >/dev/null 2>&1; then
    break
  fi
  sleep 0.25
done

# Wait briefly for leader election if starting up in multi-peer mode
for _ in $(seq 1 30); do
  if curl -fsS http://127.0.0.1:4180/v1/health | grep -q '"role":"leader"'; then
    break
  fi
  sleep 0.3
done

if [[ "$FRESH_START" -eq 1 ]]; then
  echo "Applying --fresh-start via Leader ResetRuntime RPC (preserving node.json, paired devices, and peers)..."
  curl -fsS -X POST http://127.0.0.1:4177/api/reset >/dev/null
fi

echo "[6/6] Checking archlinux peer refresh..."
ARCH_REFRESHED=0
if /mnt/c/Windows/System32/wsl.exe -l -q >/dev/null 2>&1; then
  ARCH_FLAGS="--binary $STAGE_DIR/anvil-agentd --leader http://${LEADER_IP}:4180 --advertise http://${LEADER_IP}:4181"
  if [[ "$FRESH_START" -eq 1 ]]; then
    ARCH_FLAGS="$ARCH_FLAGS --fresh-start"
  fi
  if timeout 30 /mnt/c/Windows/System32/wsl.exe -d archlinux --cd /root -- bash "$STAGE_DIR/setup-archlinux-peer.sh" $ARCH_FLAGS < /dev/null; then
    ARCH_REFRESHED=1
  fi
fi

echo ""
echo "=== PROD INSTANCE STATUS (commit $(git rev-parse --short HEAD)) ==="
echo "  Leader binary:  $BIN_DIR/anvil-agentd (release)"
echo "  Viz binary:     $BIN_DIR/anvil-viz-server (release)"
echo "  Studio UI:      $PROD_UI_DIR"
echo "  Leader data:    $DATA_DIR (persisted)"
echo "  Recordings:     $VIZ_RECORDINGS_DIR (persisted)"
echo "  Studio URL:     http://127.0.0.1:4177/  (LAN: http://${LEADER_IP}:4177/)"
echo "  Daemon HTTP:    http://${LEADER_IP}:4180"
echo ""
curl -sS http://127.0.0.1:4180/v1/cluster | python3 -m json.tool 2>/dev/null || curl -sS http://127.0.0.1:4180/v1/cluster
echo ""
if [[ "$ARCH_REFRESHED" -eq 0 ]]; then
  echo "NOTE: WSLInterop is unavailable in this shell; staged release binary is ready at $STAGE_DIR/anvil-agentd."
  echo "To refresh archlinux peer (preserving /var/lib/anvil-agentd), run in Windows PowerShell:"
  echo "  wsl -d archlinux -- bash $STAGE_DIR/setup-archlinux-peer.sh --binary $STAGE_DIR/anvil-agentd"
fi
