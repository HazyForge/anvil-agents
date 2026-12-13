#!/usr/bin/env bash
set -euo pipefail

# Canonical WSL -> Lenovo isolated multi-node Anvil Agents Lab orchestrator.
#
# Keeps your local WSL/Arch Main prod instance (`4177`/`4180`/`4181`, `~/.local/share/anvil-agentd`)
# 100% untouched while compiling on fast WSL and running unlimited Bubblewrap-sandboxed,
# btrfs-snapshottable multi-node destructive test environments on Lenovo (`ssh lenovo`).
#
# Usage:
#   ./scripts/anvil-lab.sh sync [--from-prod | --release | --debug] [--skip-ui]
#   ./scripts/anvil-lab.sh up [env] [--nodes 1|2|3] [--no-llm | --with-llm] [--fresh]
#   ./scripts/anvil-lab.sh status [env]
#   ./scripts/anvil-lab.sh cli [env] <anvil-agentd args...>
#   ./scripts/anvil-lab.sh snapshot [env] <snap-name>
#   ./scripts/anvil-lab.sh restore [env] <snap-name>
#   ./scripts/anvil-lab.sh snapshots [env]
#   ./scripts/anvil-lab.sh reset [env]
#   ./scripts/anvil-lab.sh kill-node [env] <leader|peer1|peer2|studio>
#   ./scripts/anvil-lab.sh start-node [env] <leader|peer1|peer2|studio>
#   ./scripts/anvil-lab.sh logs [env] <leader|peer1|peer2|studio> [lines]
#   ./scripts/anvil-lab.sh tunnel [env] [--bg | --stop]
#   ./scripts/anvil-lab.sh down [env]
#   ./scripts/anvil-lab.sh destroy [env]

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LAB_HOST="${ANVIL_LAB_HOST:-lenovo}"
REMOTE_ROOT="\$HOME/anvil-lab"
REMOTE_SCRIPT="\$HOME/anvil-lab/remote-lab.sh"
TUNNEL_DIR="${XDG_RUNTIME_DIR:-/tmp}/anvil-lab-tunnels"

die() {
  echo "error: $*" >&2
  exit 1
}

sync_remote_script() {
  ssh -o BatchMode=yes "$LAB_HOST" "mkdir -p ~/anvil-lab/bin ~/anvil-lab/ui ~/anvil-lab/envs"
  rsync -az --chmod=F755 "$REPO_ROOT/scripts/anvil-lab-remote.sh" "$LAB_HOST:anvil-lab/remote-lab.sh"
}

cmd_sync() {
  local mode="release"
  local skip_ui=0
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --from-prod) mode="prod"; shift ;;
      --release) mode="release"; shift ;;
      --debug) mode="debug"; shift ;;
      --skip-ui) skip_ui=1; shift ;;
      *) die "unknown sync option '$1'" ;;
    esac
  done

  sync_remote_script

  local bin_agentd bin_viz ui_src
  case "$mode" in
    prod)
      bin_agentd="$HOME/.local/bin/anvil-agentd"
      bin_viz="$HOME/.local/bin/anvil-viz-server"
      ui_src="$HOME/.local/share/anvil-agents/prod/ui"
      [[ -x "$bin_agentd" && -x "$bin_viz" ]] || die "prod binaries missing in ~/.local/bin; use --release or --debug"
      ;;
    release)
      echo "[1/3] Building --release binaries on WSL (never touches local prod)..."
      (cd "$REPO_ROOT" && cargo build --release --bin anvil-agentd --bin anvil-viz-server)
      bin_agentd="$REPO_ROOT/target/release/anvil-agentd"
      bin_viz="$REPO_ROOT/target/release/anvil-viz-server"
      if (( skip_ui == 0 )); then
        echo "[2/3] Building Studio UI bundle..."
        (cd "$REPO_ROOT/apps/excalidraw-bridge" && npm run build)
      fi
      ui_src="$REPO_ROOT/apps/excalidraw-bridge/dist"
      ;;
    debug)
      echo "[1/3] Building fast --debug binaries on WSL (never touches local prod)..."
      (cd "$REPO_ROOT" && cargo build --bin anvil-agentd --bin anvil-viz-server)
      bin_agentd="$REPO_ROOT/target/debug/anvil-agentd"
      bin_viz="$REPO_ROOT/target/debug/anvil-viz-server"
      if (( skip_ui == 0 )); then
        echo "[2/3] Building Studio UI bundle..."
        (cd "$REPO_ROOT/apps/excalidraw-bridge" && npm run build)
      fi
      ui_src="$REPO_ROOT/apps/excalidraw-bridge/dist"
      ;;
  esac

  echo "[3/3] Syncing binaries & UI bundle to $LAB_HOST:~/anvil-lab/ ..."
  rsync -az --chmod=F755 "$bin_agentd" "$LAB_HOST:anvil-lab/bin/anvil-agentd.new"
  rsync -az --chmod=F755 "$bin_viz" "$LAB_HOST:anvil-lab/bin/anvil-viz-server.new"
  ssh -o BatchMode=yes "$LAB_HOST" "mv -f ~/anvil-lab/bin/anvil-agentd.new ~/anvil-lab/bin/anvil-agentd && mv -f ~/anvil-lab/bin/anvil-viz-server.new ~/anvil-lab/bin/anvil-viz-server"
  if [[ -d "$ui_src" ]]; then
    rsync -az --delete "$ui_src/" "$LAB_HOST:anvil-lab/ui/"
  fi
  echo "Synced ($mode) to $LAB_HOST:~/anvil-lab/."
}

cmd_tunnel() {
  local env="dev"
  local bg=0
  local stop=0
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --bg) bg=1; shift ;;
      --stop) stop=1; shift ;;
      -*) die "unknown tunnel option '$1'" ;;
      *) env="$1"; shift ;;
    esac
  done

  mkdir -p "$TUNNEL_DIR"
  local ctl="$TUNNEL_DIR/${env}.sock"
  if (( stop == 1 )); then
    if [[ -S "$ctl" ]]; then
      ssh -S "$ctl" -O exit "$LAB_HOST" >/dev/null 2>&1 || true
      rm -f "$ctl"
      echo "Closed SSH tunnel for lab env '$env'."
    else
      echo "No active SSH tunnel found for lab env '$env'."
    fi
    return 0
  fi

  local ports_kv
  ports_kv="$(ssh -o BatchMode=yes "$LAB_HOST" "bash ~/anvil-lab/remote-lab.sh env-ports '$env'")"
  eval "$ports_kv"

  local forwards=(
    -L "127.0.0.1:${STUDIO_PORT}:127.0.0.1:${STUDIO_PORT}"
    -L "127.0.0.1:${LEADER_PORT}:127.0.0.1:${LEADER_PORT}"
  )
  if (( NODES >= 2 )); then
    forwards+=(-L "127.0.0.1:${PEER1_PORT}:127.0.0.1:${PEER1_PORT}")
  fi
  if (( NODES >= 3 )); then
    forwards+=(-L "127.0.0.1:${PEER2_PORT}:127.0.0.1:${PEER2_PORT}")
  fi

  if (( bg == 1 )); then
    [[ -S "$ctl" ]] && ssh -S "$ctl" -O exit "$LAB_HOST" >/dev/null 2>&1 || true
    rm -f "$ctl"
    ssh -f -N -M -S "$ctl" -o BatchMode=yes -o ExitOnForwardFailure=yes "${forwards[@]}" "$LAB_HOST"
    echo "Tunnel open (background) for lab env '$env':"
    echo "  Lab Studio UI: http://127.0.0.1:${STUDIO_PORT}/"
    echo "  Lab Leader:    http://127.0.0.1:${LEADER_PORT}/"
    (( NODES >= 2 )) && echo "  Lab Peer 1:    http://127.0.0.1:${PEER1_PORT}/"
    (( NODES >= 3 )) && echo "  Lab Peer 2:    http://127.0.0.1:${PEER2_PORT}/"
    echo "  Close with:    ./scripts/anvil-lab.sh tunnel $env --stop"
  else
    echo "Forwarding lab env '$env' (Ctrl+C to close):"
    echo "  Lab Studio UI: http://127.0.0.1:${STUDIO_PORT}/"
    echo "  Lab Leader:    http://127.0.0.1:${LEADER_PORT}/"
    exec ssh -N -o BatchMode=yes -o ExitOnForwardFailure=yes "${forwards[@]}" "$LAB_HOST"
  fi
}

usage() {
  sed -n '3,26p' "$0" | sed 's/^# \{0,1\}//'
}

CMD="${1:-help}"
shift || true

case "$CMD" in
  help|-h|--help)
    usage
    ;;
  sync)
    cmd_sync "$@"
    ;;
  tunnel)
    cmd_tunnel "$@"
    ;;
  up|down|reset|destroy|snapshot|restore|snapshots|kill-node|start-node|cli|logs|status)
    sync_remote_script
    # Pass arguments safely quoted to Lenovo.
    remote_args=()
    for arg in "$@"; do
      remote_args+=("$(printf '%q' "$arg")")
    done
    ssh -o BatchMode=yes "$LAB_HOST" "bash ~/anvil-lab/remote-lab.sh $(printf '%q' "$CMD") ${remote_args[*]:-}"
    ;;
  *)
    die "unknown command '$CMD' (run './scripts/anvil-lab.sh --help')"
    ;;
esac
