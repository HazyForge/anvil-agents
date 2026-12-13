#!/usr/bin/env bash
set -euo pipefail

# Lenovo-side Bubblewrap + btrfs CoW isolated multi-node Anvil Agents Lab manager.
#
# Runs completely unprivileged (zero sudo) with kernel PID/UTS/mount namespace isolation:
# - Host OS (/usr, /etc, /opt) is mounted strictly read-only.
# - Host /home is hidden behind a fresh tmpfs; each virtual node only sees its own
#   disposable /home/anvil, /var/lib/anvil-agentd, /run/anvil, and /tmp.
# - Killing a node's bwrap PID reaps every child process inside its PID namespace.
# - btrfs reflinks (`cp --reflink=auto`) provide instant snapshots & destructive resets.
# - All listeners bind strictly to 127.0.0.1 on dedicated lab ports (14177+ / 14180+).

LAB_ROOT="${ANVIL_LAB_ROOT:-$HOME/anvil-lab}"
BIN_DIR="$LAB_ROOT/bin"
UI_DIR="$LAB_ROOT/ui"
ENVS_DIR="$LAB_ROOT/envs"
mkdir -p "$BIN_DIR" "$UI_DIR" "$ENVS_DIR"

export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
export DBUS_SESSION_BUS_ADDRESS="${DBUS_SESSION_BUS_ADDRESS:-unix:path=$XDG_RUNTIME_DIR/bus}"

die() {
  echo "error: $*" >&2
  exit 1
}

validate_name() {
  local name="$1"
  [[ "$name" =~ ^[a-zA-Z0-9][a-zA-Z0-9._-]{0,31}$ ]] || die "invalid name '$name' (use [a-zA-Z0-9._-])"
}

allocate_slot() {
  local env="$1"
  local conf="$ENVS_DIR/$env/env.conf"
  if [[ -f "$conf" ]]; then
    # shellcheck disable=SC1090
    source "$conf"
    echo "$SLOT"
    return 0
  fi
  if [[ "$env" == "dev" ]]; then
    echo 0
    return 0
  fi
  local used=" "
  local f s
  for f in "$ENVS_DIR"/*/env.conf; do
    [[ -f "$f" ]] || continue
    s="$(grep '^SLOT=' "$f" | head -n1 | cut -d= -f2 || true)"
    [[ -n "$s" ]] && used="${used}${s} "
  done
  for s in $(seq 1 19); do
    if [[ "$used" != *" $s "* ]]; then
      echo "$s"
      return 0
    fi
  done
  die "all 20 lab port slots are in use; destroy an unused environment first"
}

load_env_conf() {
  local env="$1"
  local conf="$ENVS_DIR/$env/env.conf"
  [[ -f "$conf" ]] || die "lab environment '$env' does not exist (run 'up $env' first)"
  # shellcheck disable=SC1090
  source "$conf"
  if [[ -f "$ENVS_DIR/$env/secrets.env" ]]; then
    # shellcheck disable=SC1090
    source "$ENVS_DIR/$env/secrets.env"
  fi
}

ensure_env_initialized() {
  local env="$1"
  local nodes="$2"
  local llm_mode="$3"
  local env_dir="$ENVS_DIR/$env"
  mkdir -p "$env_dir/nodes" "$env_dir/snapshots" "$env_dir/logs"
  if [[ ! -f "$env_dir/env.conf" ]]; then
    local slot
    slot="$(allocate_slot "$env")"
    local base_offset=$((slot * 20))
    cat > "$env_dir/env.conf" <<EOF
ENV_NAME=$env
SLOT=$slot
NODES=$nodes
LLM_MODE=$llm_mode
STUDIO_PORT=$((14177 + base_offset))
LEADER_PORT=$((14180 + base_offset))
PEER1_PORT=$((14181 + base_offset))
PEER2_PORT=$((14182 + base_offset))
EOF
  else
    # Update mutable launch options (nodes / llm_mode) while preserving assigned port slot.
    sed -i "s/^NODES=.*/NODES=$nodes/" "$env_dir/env.conf"
    sed -i "s/^LLM_MODE=.*/LLM_MODE=$llm_mode/" "$env_dir/env.conf"
  fi

  if [[ ! -f "$env_dir/secrets.env" ]]; then
    umask 077
    local ctok atok
    ctok="anv_lab_cluster_$(python3 -c 'import secrets; print(secrets.token_hex(20))')"
    atok="anv_lab_admin_$(python3 -c 'import secrets; print(secrets.token_hex(20))')"
    cat > "$env_dir/secrets.env" <<EOF
ANVIL_CLUSTER_TOKEN=$ctok
ANVIL_ADMIN_TOKEN=$atok
EOF
    chmod 600 "$env_dir/secrets.env"
  fi
  load_env_conf "$env"
}

node_port() {
  local node="$1"
  case "$node" in
    leader) echo "$LEADER_PORT" ;;
    peer1) echo "$PEER1_PORT" ;;
    peer2) echo "$PEER2_PORT" ;;
    studio) echo "$STUDIO_PORT" ;;
    *) die "unknown node '$node' (expected leader|peer1|peer2|studio)" ;;
  esac
}

node_list_for_env() {
  local nodes="$1"
  if (( nodes >= 3 )); then
    echo "leader peer1 peer2"
  elif (( nodes == 2 )); then
    echo "leader peer1"
  else
    echo "leader"
  fi
}

unit_name() {
  local env="$1"
  local node="$2"
  echo "anvil-lab-${env}-${node}.service"
}

is_unit_running() {
  local env="$1"
  local node="$2"
  local unit
  unit="$(unit_name "$env" "$node")"
  systemctl --user is-active --quiet "$unit" 2>/dev/null
}

unit_main_pid() {
  local env="$1"
  local node="$2"
  local unit
  unit="$(unit_name "$env" "$node")"
  systemctl --user show -p MainPID --value "$unit" 2>/dev/null || echo 0
}

stop_unit() {
  local env="$1"
  local node="$2"
  local signal="${3:-TERM}"
  local unit
  unit="$(unit_name "$env" "$node")"
  if [[ "$signal" == "KILL" ]]; then
    systemctl --user kill -s SIGKILL "$unit" >/dev/null 2>&1 || true
    systemctl --user reset-failed "$unit" >/dev/null 2>&1 || true
  else
    systemctl --user stop "$unit" >/dev/null 2>&1 || true
    systemctl --user reset-failed "$unit" >/dev/null 2>&1 || true
  fi
}

seed_node_home() {
  local env_dir="$1"
  local node="$2"
  local llm_mode="$3"
  local node_dir="$env_dir/nodes/$node"
  local nhome="$node_dir/home"
  mkdir -p "$nhome" "$node_dir/data" "$node_dir/run" "$nhome/.cargo" "$nhome/.local/share" "$nhome/.config"

  if [[ ! -f "$nhome/.gitconfig" ]]; then
    cat > "$nhome/.gitconfig" <<'EOF'
[user]
	name = Anvil Lab
	email = lab@anvil.local
[init]
	defaultBranch = master
EOF
  fi

  if [[ "$llm_mode" == "live" ]]; then
    # Copy ONLY minimal auth JSON snapshots into the disposable sandbox home (never mount host auth RW).
    if [[ -f "$HOME/.codex/auth.json" ]]; then
      mkdir -p "$nhome/.codex"
      install -m 0600 "$HOME/.codex/auth.json" "$nhome/.codex/auth.json"
    fi
    if [[ -f "$HOME/.pi/agent/auth.json" ]]; then
      mkdir -p "$nhome/.pi/agent"
      install -m 0600 "$HOME/.pi/agent/auth.json" "$nhome/.pi/agent/auth.json"
    fi
    if [[ -f "$HOME/.claude/.credentials.json" ]]; then
      mkdir -p "$nhome/.claude"
      install -m 0600 "$HOME/.claude/.credentials.json" "$nhome/.claude/.credentials.json"
    fi
  else
    rm -rf "$nhome/.codex" "$nhome/.pi" "$nhome/.claude"
  fi
}

build_bwrap_common_args() {
  local hostname_val="$1"
  local nhome="$2"
  local ndata="$3"
  local nrun="$4"
  local sandbox_path="/opt/anvil-lab/bin"
  if [[ -d "$HOME/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin" ]]; then
    sandbox_path="$sandbox_path:/opt/toolchain/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
  fi
  if [[ -d "$HOME/.cargo/bin" ]]; then
    sandbox_path="$sandbox_path:/opt/toolchain/cargo/bin"
  fi
  if [[ -d "$HOME/.local/share/mise/installs/codex/latest/bin" ]]; then
    sandbox_path="$sandbox_path:/opt/toolchain/mise-installs/codex/latest/bin"
  fi
  sandbox_path="$sandbox_path:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"

  BWRAP_ARGS=(
    --ro-bind /usr /usr
    --ro-bind /etc /etc
    --symlink usr/bin /bin
    --symlink usr/bin /sbin
    --symlink usr/lib /lib
    --symlink usr/lib /lib64
    --proc /proc
    --dev /dev
    --tmpfs /tmp
    --tmpfs /run
    --tmpfs /var
    --tmpfs /home
    --dir /var/lib
    --dir /opt
    --dir /opt/anvil-lab
    --dir /opt/toolchain
    --ro-bind "$BIN_DIR" /opt/anvil-lab/bin
    --ro-bind "$UI_DIR" /opt/anvil-lab/ui
    --bind "$nhome" /home/anvil
    --bind "$ndata" /var/lib/anvil-agentd
    --bind "$nrun" /run/anvil
    --chdir /var/lib/anvil-agentd
    --clearenv
    --setenv HOME /home/anvil
    --setenv USER anvil
    --setenv LOGNAME anvil
    --setenv XDG_RUNTIME_DIR /run/anvil
    --setenv XDG_DATA_HOME /home/anvil/.local/share
    --setenv XDG_CONFIG_HOME /home/anvil/.config
    --setenv CARGO_HOME /home/anvil/.cargo
    --setenv RUSTUP_HOME /opt/toolchain/rustup
    --setenv PATH "$sandbox_path"
    --setenv TERM xterm-256color
    --setenv ANVIL_CLUSTER_TOKEN "$ANVIL_CLUSTER_TOKEN"
    --setenv ANVIL_ADMIN_TOKEN "$ANVIL_ADMIN_TOKEN"
    --unshare-pid
    --unshare-uts
    --hostname "$hostname_val"
    --die-with-parent
  )

  [[ -d /opt ]] && BWRAP_ARGS+=(--ro-bind /opt /opt/host-opt)
  [[ -d "$HOME/.cargo" ]] && BWRAP_ARGS+=(--ro-bind "$HOME/.cargo" /opt/toolchain/cargo)
  [[ -d "$HOME/.rustup" ]] && BWRAP_ARGS+=(--ro-bind "$HOME/.rustup" /opt/toolchain/rustup)
  [[ -d "$HOME/.local/share/mise/installs" ]] && BWRAP_ARGS+=(--ro-bind "$HOME/.local/share/mise/installs" /opt/toolchain/mise-installs)
}

start_daemon_node() {
  local env="$1"
  local node="$2"
  load_env_conf "$env"
  [[ -x "$BIN_DIR/anvil-agentd" ]] || die "missing $BIN_DIR/anvil-agentd — run './scripts/anvil-lab.sh sync' first"

  local env_dir="$ENVS_DIR/$env"
  local node_dir="$env_dir/nodes/$node"
  local log_file="$env_dir/logs/${node}.log"
  local unit
  unit="$(unit_name "$env" "$node")"

  if is_unit_running "$env" "$node"; then
    echo "  [$env/$node] already running (pid $(unit_main_pid "$env" "$node"))"
    return 0
  fi
  systemctl --user reset-failed "$unit" >/dev/null 2>&1 || true

  seed_node_home "$env_dir" "$node" "$LLM_MODE"
  rm -f "$node_dir/run/anvil-agentd/daemon.sock" 2>/dev/null || true

  local my_port
  my_port="$(node_port "$node")"
  local peer_flags=()
  local other other_port
  for other in $(node_list_for_env "$NODES"); do
    [[ "$other" == "$node" ]] && continue
    other_port="$(node_port "$other")"
    peer_flags+=(--peer "http://127.0.0.1:$other_port")
  done

  local llm_flags=()
  if [[ "$LLM_MODE" != "live" ]]; then
    llm_flags+=(--no-llm)
  fi

  build_bwrap_common_args "anvil-${env}-${node}" "$node_dir/home" "$node_dir/data" "$node_dir/run"

  systemd-run --user \
    --unit="$unit" \
    --description="Anvil Lab ${env}/${node} (bwrap sandbox)" \
    --collect \
    --property="Type=simple" \
    --property="KillMode=control-group" \
    --property="MemoryHigh=512M" \
    --property="MemoryMax=900M" \
    --property="StandardOutput=append:$log_file" \
    --property="StandardError=append:$log_file" \
    -- \
    /usr/bin/bwrap "${BWRAP_ARGS[@]}" \
      /opt/anvil-lab/bin/anvil-agentd run \
        --data-dir /var/lib/anvil-agentd \
        --http-bind "127.0.0.1:$my_port" \
        --advertise "http://127.0.0.1:$my_port" \
        --node-label "${env}-${node}" \
        --mesh static \
        --failover auto \
        --auth-mode paired \
        --capability "anvil-lab" \
        --capability "sandboxed" \
        "${peer_flags[@]}" \
        "${llm_flags[@]}" >/dev/null
  echo "  [$env/$node] started sandboxed unit=$unit pid=$(unit_main_pid "$env" "$node") port=$my_port"
}

start_studio_node() {
  local env="$1"
  load_env_conf "$env"
  [[ -x "$BIN_DIR/anvil-viz-server" ]] || die "missing $BIN_DIR/anvil-viz-server — run './scripts/anvil-lab.sh sync' first"

  local env_dir="$ENVS_DIR/$env"
  local studio_dir="$env_dir/nodes/studio"
  local leader_run="$env_dir/nodes/leader/run"
  local log_file="$env_dir/logs/studio.log"
  local unit
  unit="$(unit_name "$env" "studio")"

  if is_unit_running "$env" "studio"; then
    echo "  [$env/studio] already running (pid $(unit_main_pid "$env" "studio"))"
    return 0
  fi
  systemctl --user reset-failed "$unit" >/dev/null 2>&1 || true

  mkdir -p "$studio_dir/home" "$studio_dir/data/recordings" "$studio_dir/run"
  for _ in $(seq 1 40); do
    [[ -S "$leader_run/anvil-agentd/daemon.sock" ]] && break
    sleep 0.2
  done
  [[ -S "$leader_run/anvil-agentd/daemon.sock" ]] || die "leader socket did not appear at $leader_run/anvil-agentd/daemon.sock"

  build_bwrap_common_args "anvil-${env}-studio" "$studio_dir/home" "$studio_dir/data" "$studio_dir/run"
  BWRAP_ARGS+=(
    --bind "$leader_run" /run/leader
    --bind "$studio_dir/data" /var/lib/anvil-viz
    --setenv ANVIL_DAEMON_SOCKET /run/leader/anvil-agentd/daemon.sock
    --setenv ANVIL_VIZ_HOST 127.0.0.1
    --setenv ANVIL_VIZ_PORT "$STUDIO_PORT"
    --setenv ANVIL_VIZ_RECORDINGS_DIR /var/lib/anvil-viz/recordings
    --setenv ANVIL_VIZ_STATIC_DIR /opt/anvil-lab/ui
  )

  systemd-run --user \
    --unit="$unit" \
    --description="Anvil Lab ${env}/studio (bwrap sandbox)" \
    --collect \
    --property="Type=simple" \
    --property="KillMode=control-group" \
    --property="MemoryHigh=256M" \
    --property="MemoryMax=512M" \
    --property="StandardOutput=append:$log_file" \
    --property="StandardError=append:$log_file" \
    -- \
    /usr/bin/bwrap "${BWRAP_ARGS[@]}" \
      /opt/anvil-lab/bin/anvil-viz-server >/dev/null
  echo "  [$env/studio] started sandboxed unit=$unit pid=$(unit_main_pid "$env" "studio") port=$STUDIO_PORT"
}

wait_env_ready() {
  local env="$1"
  load_env_conf "$env"
  local node port ok
  for node in $(node_list_for_env "$NODES"); do
    port="$(node_port "$node")"
    ok=0
    for _ in $(seq 1 50); do
      if curl -fsS "http://127.0.0.1:$port/v1/health" >/dev/null 2>&1; then
        ok=1
        break
      fi
      sleep 0.2
    done
    (( ok == 1 )) || die "node '$node' failed health check on port $port (see logs: $ENVS_DIR/$env/logs/${node}.log)"
  done

  # Wait for leader election across nodes.
  local elected=0
  for _ in $(seq 1 40); do
    for node in $(node_list_for_env "$NODES"); do
      port="$(node_port "$node")"
      if curl -fsS "http://127.0.0.1:$port/v1/health" 2>/dev/null | grep -q '"role":"leader"'; then
        elected=1
        break
      fi
    done
    (( elected == 1 )) && break
    sleep 0.25
  done

  for _ in $(seq 1 40); do
    if curl -fsS "http://127.0.0.1:$STUDIO_PORT/api/state" >/dev/null 2>&1; then
      break
    fi
    sleep 0.25
  done
}

cmd_up() {
  local env="dev"
  local nodes=2
  local llm_mode="no-llm"
  local fresh=0
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --nodes) nodes="${2:-2}"; shift 2 ;;
      --live-llm|--with-llm) llm_mode="live"; shift ;;
      --no-llm) llm_mode="no-llm"; shift ;;
      --fresh) fresh=1; shift ;;
      -*) die "unknown up option '$1'" ;;
      *) env="$1"; shift ;;
    esac
  done
  validate_name "$env"
  (( nodes >= 1 && nodes <= 3 )) || die "--nodes must be 1, 2, or 3"

  if (( fresh == 1 )) && [[ -d "$ENVS_DIR/$env" ]]; then
    cmd_down "$env" >/dev/null 2>&1 || true
    rm -rf "$ENVS_DIR/$env/nodes" "$ENVS_DIR/$env/logs"
  fi

  ensure_env_initialized "$env" "$nodes" "$llm_mode"
  echo "Starting Anvil Lab env '$env' (nodes=$NODES, llm=$LLM_MODE, leader=:$LEADER_PORT, studio=:$STUDIO_PORT)..."
  local node
  for node in $(node_list_for_env "$NODES"); do
    start_daemon_node "$env" "$node"
  done
  start_studio_node "$env"
  wait_env_ready "$env"
  cmd_status "$env"
}

cmd_down() {
  local env="${1:-dev}"
  validate_name "$env"
  local env_dir="$ENVS_DIR/$env"
  [[ -d "$env_dir" ]] || { echo "env '$env' not found"; return 0; }
  local n
  for n in studio peer2 peer1 leader; do
    stop_unit "$env" "$n" TERM
  done
  echo "Stopped Anvil Lab env '$env'."
}

cmd_reset() {
  local env="${1:-dev}"
  validate_name "$env"
  load_env_conf "$env"
  local nodes="$NODES"
  local llm_mode="$LLM_MODE"
  cmd_down "$env"
  rm -rf "$ENVS_DIR/$env/nodes" "$ENVS_DIR/$env/logs" "$ENVS_DIR/$env/secrets.env"
  cmd_up "$env" --nodes "$nodes" $( [[ "$llm_mode" == "live" ]] && echo "--with-llm" || echo "--no-llm" )
}

cmd_destroy() {
  local env="${1:-dev}"
  validate_name "$env"
  cmd_down "$env" || true
  rm -rf "$ENVS_DIR/$env"
  echo "Destroyed Anvil Lab env '$env' completely."
}

cmd_snapshot() {
  local env="${1:-dev}"
  local snap="${2:-}"
  [[ -n "$snap" ]] || die "usage: snapshot <env> <snapshot-name>"
  validate_name "$env"
  validate_name "$snap"
  load_env_conf "$env"
  local env_dir="$ENVS_DIR/$env"
  local snap_dir="$env_dir/snapshots/$snap"
  local was_running=0
  is_unit_running "$env" "leader" && was_running=1

  cmd_down "$env" >/dev/null
  rm -rf "$snap_dir"
  mkdir -p "$snap_dir"
  cp --reflink=auto -a "$env_dir/nodes" "$snap_dir/nodes"
  cp -a "$env_dir/env.conf" "$env_dir/secrets.env" "$snap_dir/"
  echo "Created btrfs CoW snapshot '$snap' for lab env '$env' ($snap_dir)."
  if (( was_running == 1 )); then
    cmd_up "$env" --nodes "$NODES" $( [[ "$LLM_MODE" == "live" ]] && echo "--with-llm" || echo "--no-llm" ) >/dev/null
    echo "Resumed lab env '$env'."
  fi
}

cmd_restore() {
  local env="${1:-dev}"
  local snap="${2:-}"
  [[ -n "$snap" ]] || die "usage: restore <env> <snapshot-name>"
  validate_name "$env"
  validate_name "$snap"
  local env_dir="$ENVS_DIR/$env"
  local snap_dir="$env_dir/snapshots/$snap"
  [[ -d "$snap_dir/nodes" ]] || die "snapshot '$snap' not found in env '$env'"

  cmd_down "$env" >/dev/null 2>&1 || true
  rm -rf "$env_dir/nodes"
  cp --reflink=auto -a "$snap_dir/nodes" "$env_dir/nodes"
  cp -a "$snap_dir/env.conf" "$snap_dir/secrets.env" "$env_dir/"
  rm -f "$env_dir"/nodes/*/bwrap.pid
  load_env_conf "$env"
  echo "Restored btrfs CoW snapshot '$snap' into lab env '$env'."
  cmd_up "$env" --nodes "$NODES" $( [[ "$LLM_MODE" == "live" ]] && echo "--with-llm" || echo "--no-llm" )
}

cmd_snapshots() {
  local env="${1:-dev}"
  validate_name "$env"
  local dir="$ENVS_DIR/$env/snapshots"
  if [[ ! -d "$dir" ]] || [[ -z "$(ls -A "$dir" 2>/dev/null)" ]]; then
    echo "(no snapshots for '$env')"
    return 0
  fi
  ls -lt "$dir"
}

cmd_kill_node() {
  local env="${1:-dev}"
  local node="${2:-leader}"
  validate_name "$env"
  load_env_conf "$env"
  stop_unit "$env" "$node" KILL
  echo "Hard-killed (SIGKILL) sandboxed node '$env/$node'."
}

cmd_start_node() {
  local env="${1:-dev}"
  local node="${2:-leader}"
  validate_name "$env"
  load_env_conf "$env"
  if [[ "$node" == "studio" ]]; then
    start_studio_node "$env"
  else
    start_daemon_node "$env" "$node"
  fi
}

cmd_cli() {
  local env="$1"
  shift
  validate_name "$env"
  load_env_conf "$env"
  [[ -x "$BIN_DIR/anvil-agentd" ]] || die "missing $BIN_DIR/anvil-agentd"
  local sock="$ENVS_DIR/$env/nodes/leader/run/anvil-agentd/daemon.sock"
  local target_port="$LEADER_PORT"
  # If leader was chaos-killed, auto-target the first healthy surviving peer over HTTP!
  if [[ -S "$sock" ]] && is_unit_running "$env" "leader"; then
    "$BIN_DIR/anvil-agentd" "$@" --socket "$sock"
  else
    local node p
    for node in $(node_list_for_env "$NODES"); do
      p="$(node_port "$node")"
      if curl -fsS "http://127.0.0.1:$p/v1/health" >/dev/null 2>&1; then
        target_port="$p"
        break
      fi
    done
    ANVIL_AGENTD_TOKEN="$ANVIL_ADMIN_TOKEN" "$BIN_DIR/anvil-agentd" "$@" --remote "http://127.0.0.1:$target_port"
  fi
}

cmd_logs() {
  local env="${1:-dev}"
  local node="${2:-leader}"
  local lines="${3:-60}"
  validate_name "$env"
  local f="$ENVS_DIR/$env/logs/${node}.log"
  [[ -f "$f" ]] || die "no log file at $f"
  tail -n "$lines" "$f"
}

cmd_status() {
  local target="${1:-}"
  echo "=== Lenovo Host ==="
  free -h | awk 'NR<=2{print "  " $0}'
  df -h / | awk 'NR==2{print "  Disk /: " $4 " free / " $2 " (" $5 " used)"}'
  echo "  Binaries: $(ls -lh "$BIN_DIR/anvil-agentd" "$BIN_DIR/anvil-viz-server" 2>/dev/null | awk '{print $9 "(" $5 ")"}' | tr '\n' ' ')"
  echo ""

  local dirs=()
  if [[ -n "$target" ]]; then
    validate_name "$target"
    [[ -d "$ENVS_DIR/$target" ]] || { echo "Lab env '$target' not found."; return 0; }
    dirs=("$ENVS_DIR/$target")
  else
    local d
    for d in "$ENVS_DIR"/*; do
      [[ -d "$d" ]] && dirs+=("$d")
    done
  fi

  if (( ${#dirs[@]} == 0 )); then
    echo "No lab environments created yet."
    return 0
  fi

  local d env node port state health role seq
  for d in "${dirs[@]}"; do
    env="$(basename "$d")"
    load_env_conf "$env"
    echo "=== Lab Env: $env (slot=$SLOT, nodes=$NODES, llm=$LLM_MODE, studio=:$STUDIO_PORT) ==="
    for node in $(node_list_for_env "$NODES") studio; do
      port="$(node_port "$node")"
      if is_unit_running "$env" "$node"; then
        state="UP(pid=$(unit_main_pid "$env" "$node"))"
      else
        state="DOWN"
      fi
      if [[ "$node" == "studio" ]]; then
        if curl -fsS "http://127.0.0.1:$port/api/state" >/dev/null 2>&1; then
          echo "  studio   :$port  $state  http://127.0.0.1:$port/ (ready)"
        else
          echo "  studio   :$port  $state"
        fi
      else
        health="$(curl -fsS "http://127.0.0.1:$port/v1/health" 2>/dev/null || true)"
        if [[ -n "$health" ]]; then
          role="$(python3 -c 'import sys,json; d=json.loads(sys.argv[1]); print(d.get("role",{}).get("role","?"))' "$health" 2>/dev/null || echo "?")"
          seq="$(python3 -c 'import sys,json; d=json.loads(sys.argv[1]); c=d.get("head_cursor",{}); print("t%s:s%s" % (c.get("term",0), c.get("seq",0)))' "$health" 2>/dev/null || echo "?")"
          echo "  $node  :$port  $state  role=$role  cursor=$seq"
        else
          echo "  $node  :$port  $state  health=unreachable"
        fi
      fi
    done
  done
}

cmd_env_ports() {
  local env="${1:-dev}"
  validate_name "$env"
  load_env_conf "$env"
  echo "STUDIO_PORT=$STUDIO_PORT LEADER_PORT=$LEADER_PORT PEER1_PORT=$PEER1_PORT PEER2_PORT=$PEER2_PORT NODES=$NODES"
}

CMD="${1:-status}"
shift || true
case "$CMD" in
  up) cmd_up "$@" ;;
  down) cmd_down "$@" ;;
  reset) cmd_reset "$@" ;;
  destroy) cmd_destroy "$@" ;;
  snapshot) cmd_snapshot "$@" ;;
  restore) cmd_restore "$@" ;;
  snapshots) cmd_snapshots "$@" ;;
  kill-node) cmd_kill_node "$@" ;;
  start-node) cmd_start_node "$@" ;;
  cli) cmd_cli "$@" ;;
  logs) cmd_logs "$@" ;;
  status) cmd_status "$@" ;;
  env-ports) cmd_env_ports "$@" ;;
  *) die "unknown command '$CMD'" ;;
esac
