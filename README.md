# Anvil Agents

Anvil Agents is starting fresh from scratch as a local-first multi-project agent harness written in Rust, built one abstraction at a time.

> The legacy Go / Kubernetes operator remains preserved in git history at `c4fabcd`.

## Current Stage: Evidence-Backed Scenario Specifications

Before implementing each abstraction, the target behaviors and edge cases are specified in [scenarios/README.md](scenarios/README.md), grounded in real user chat patterns extracted from local ChatGPT/Codex desktop and iOS-remote sessions.

## Dedicated Background Daemon (`anvil-agentd`)

`anvil-agentd` is the clean-slate background runtime daemon dedicated strictly to Anvil Agents (separate from `anvild`). It decouples the headless agent runtime (`anvil-runtime`) and typed wire protocol (`anvil-protocol`) from any single UI so mobile apps (chat slice), TUIs, desktop apps, CLIs, and Iso Studio can attach independently.

```bash
# Start in background (Unix Domain Socket + HTTP/WS on 127.0.0.1:4180)
cargo run -p anvil-agentd -- start

# Check status, cluster leadership, and NetBird/Tailscale mesh adapter
cargo run -p anvil-agentd -- status
cargo run -p anvil-agentd -- cluster

# Send a message or open interactive terminal chat
cargo run -p anvil-agentd -- send "check hazy-trade status" --wait
cargo run -p anvil-agentd -- chat

# Mint a one-time pairing code for a mobile/TUI client
cargo run -p anvil-agentd -- pair --label "iPhone" --surface mobile

# Run as a symmetric peer over NetBird (preferred) or Tailscale with automatic leader failover
cargo run -p anvil-agentd -- run --mesh netbird --mesh-bind --cluster-token "$ANVIL_CLUSTER_TOKEN"

# Attach Iso Studio (`anvil-viz-server`) to the live background daemon
ANVIL_DAEMON_SOCKET="$XDG_RUNTIME_DIR/anvil-agentd/daemon.sock" cargo run -p anvil-viz-server
```
