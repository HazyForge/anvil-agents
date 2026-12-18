#!/usr/bin/env bash
set -euo pipefail

# Idempotent setup / upgrade / fresh-start script for the Arch Linux WSL peer (`archlinux`).
# Run inside the `archlinux` WSL distro as root:
#   bash setup-archlinux-peer.sh [--binary /path/to/anvil-agentd] [--leader http://127.0.0.1:4180] [--advertise http://127.0.0.1:4181] [--worker-only|--voting] [--fresh-start]
#
# What it fixes & configures:
# 1. Installs /etc/binfmt.d/WSLInterop.conf so Arch's systemd-binfmt never clears
#    /proc/sys/fs/binfmt_misc/WSLInterop across WSL2 distros on boot.
# 2. Installs the fresh `anvil-agentd` binary to /usr/local/bin/anvil-agentd.
# 3. Optionally resets stale runtime DBs/sessions (`--fresh-start`) while preserving node identity
#    or cleanly recreating /var/lib/anvil-agentd.
# 4. Installs, enables, and starts /etc/systemd/system/anvil-agentd.service so `archlinux`
#    automatically joins the `ubuntu-wsl` Leader on port 4181 as a persistent non-voting
#    `--worker-only` peer by default (pass `--voting` only if you explicitly want a voting follower).

BINARY_SRC=""
LEADER_URL="http://127.0.0.1:4180"
ADVERTISE_URL="http://127.0.0.1:4181"
HTTP_BIND="127.0.0.1:4181"
NODE_LABEL="archlinux"
DATA_DIR="/var/lib/anvil-agentd"
SOCKET_PATH="/run/anvil-agentd.sock"
FRESH_START=0
WORKER_ONLY=1

while [[ $# -gt 0 ]]; do
  case "$1" in
    --binary)
      BINARY_SRC="${2:-}"
      shift 2
      ;;
    --leader)
      LEADER_URL="${2:-}"
      shift 2
      ;;
    --advertise)
      ADVERTISE_URL="${2:-}"
      shift 2
      ;;
    --http-bind)
      HTTP_BIND="${2:-}"
      shift 2
      ;;
    --node-label)
      NODE_LABEL="${2:-}"
      shift 2
      ;;
    --worker-only)
      WORKER_ONLY=1
      shift
      ;;
    --voting)
      WORKER_ONLY=0
      shift
      ;;
    --fresh-start)
      FRESH_START=1
      shift
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

if [[ "$(id -u)" -ne 0 ]]; then
  echo "Please run as root inside the archlinux WSL distro." >&2
  exit 1
fi

echo "[1/5] Ensuring WSLInterop binfmt registration persists across Arch systemd boots..."
mkdir -p /etc/binfmt.d
echo ':WSLInterop:M::MZ::/init:PF' > /etc/binfmt.d/WSLInterop.conf
systemctl restart systemd-binfmt.service || true

echo "[2/5] Stopping any running anvil-agentd on archlinux..."
systemctl stop anvil-agentd.service 2>/dev/null || true
pkill -f '/usr/local/bin/anvil-agentd' 2>/dev/null || true
rm -f "$SOCKET_PATH"

if [[ -n "$BINARY_SRC" ]]; then
  if [[ ! -f "$BINARY_SRC" ]]; then
    echo "Error: binary not found at $BINARY_SRC" >&2
    exit 1
  fi
  echo "[3/5] Installing fresh anvil-agentd from $BINARY_SRC -> /usr/local/bin/anvil-agentd..."
  install -m 0755 "$BINARY_SRC" /usr/local/bin/anvil-agentd
else
  echo "[3/5] Keeping existing /usr/local/bin/anvil-agentd (pass --binary <path> to upgrade)."
fi

mkdir -p "$DATA_DIR"
if [[ "$FRESH_START" -eq 1 ]]; then
  echo "[4/5] Applying fresh start to $DATA_DIR (clearing stale DBs, workspaces, and sessions)..."
  rm -rf \
    "$DATA_DIR"/daemon.db* \
    "$DATA_DIR"/messages.db* \
    "$DATA_DIR"/projects.db* \
    "$DATA_DIR"/projects \
    "$DATA_DIR"/workspaces \
    "$DATA_DIR"/codex-sessions \
    "$DATA_DIR"/pi-sessions \
    "$DATA_DIR"/agy-sessions \
    "$DATA_DIR"/anvil-agentd.pid
else
  echo "[4/5] Preserving existing $DATA_DIR state (pass --fresh-start to wipe stale DBs)."
fi

if [[ -f /mnt/wsl/anvil-stage/cluster-secrets.env ]]; then
  install -m 0600 /mnt/wsl/anvil-stage/cluster-secrets.env /etc/anvil-agentd-secrets.env
fi

EXTRA_ROLE_ARGS=""
ROLE_DESC="non-voting worker peer"
if [[ "$WORKER_ONLY" -eq 1 ]]; then
  EXTRA_ROLE_ARGS=" --worker-only"
else
  ROLE_DESC="voting follower peer"
fi

echo "[5/5] Installing and starting /etc/systemd/system/anvil-agentd.service (${ROLE_DESC})..."
cat > /etc/systemd/system/anvil-agentd.service <<EOF
[Unit]
Description=Anvil Agents Peer Daemon (${NODE_LABEL} · ${ROLE_DESC})
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
Environment=HOME=/root
Environment=PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
EnvironmentFile=-/etc/anvil-agentd-secrets.env
ExecStart=/usr/local/bin/anvil-agentd run --data-dir ${DATA_DIR} --socket ${SOCKET_PATH} --http-bind ${HTTP_BIND} --advertise ${ADVERTISE_URL} --node-label ${NODE_LABEL} --mesh static --failover auto --auth-mode paired${EXTRA_ROLE_ARGS} --peer ${LEADER_URL}
Restart=always
RestartSec=2

[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
systemctl enable --now anvil-agentd.service

echo "Waiting for archlinux peer health on ${ADVERTISE_URL}/v1/health..."
for _ in $(seq 1 30); do
  if curl -fsS --max-time 2 "${ADVERTISE_URL}/v1/health" >/dev/null 2>&1; then
    break
  fi
  sleep 0.25
done

echo "--- archlinux /v1/health ---"
curl -sS "${ADVERTISE_URL}/v1/health" || true
echo ""
echo "--- leader /v1/cluster ---"
curl -sS "${LEADER_URL}/v1/cluster" || true
echo ""
echo "Done! archlinux is now configured as a persistent systemd ${ROLE_DESC} of ${LEADER_URL}."
