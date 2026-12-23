# Anvil Agents

Anvil Agents is a local-first, multi-node Rust agent harness, Goal Director, Studio 3D Iso UI (`apps/excalidraw-bridge`), and multi-harness builder orchestrator.

> The legacy Go / Kubernetes operator remains preserved in git history at `c4fabcd`.

## Scenario Specifications

Target runtime behaviors and edge cases are documented in [scenarios/README.md](scenarios/README.md), grounded in real multi-project workflows.

## Dedicated Background Daemon (`anvil-agentd`)

`anvil-agentd` is the headless background runtime daemon (`anvil-runtime` + `anvil-protocol`). Mobile apps, TUIs, Desktop (`apps/anvil-desktop`), CLIs, and Iso Studio (`anvil-viz-server`) attach independently over UDS or authenticated HTTP/WS.

```bash
# Start in background (Unix Domain Socket + HTTP/WS on 127.0.0.1:4180)
cargo run -p anvil-agentd -- start

# Check status, cluster leadership, and NetBird/Tailscale mesh adapter
cargo run -p anvil-agentd -- status
cargo run -p anvil-agentd -- cluster

# Globally pause / resume all heavy autonomous loops & builders (preserving per-project pause state)
cargo run -p anvil-agentd -- pause-all --reason "cooling laptop"
cargo run -p anvil-agentd -- resume-all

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

## Control-Plane Model Routing, Policies & Error Recovery

### Provider Prefixes & Multi-Tier Fallback (`anvil-categorizer`)
Control-plane building slots (`categorizer`, `outbound_composer`, `lane_q`, `lane_unsure`, `system_ops`, `goal_director`, `quota_strategist`, `efficiency_architect`, `aside_advisor`, `human_trier`, `inbox_steward`, `project_manager`, and per-project `project_manager:<project_id>`) resolve live model specs with automatic multi-tier fallback:
- **Subscription CLI pools:** `codex/<model>[:effort]` (`openai-codex`), `agy/<model>` (`google-ai-ultra` for Gemini or `antigravity-3p` for 3P models), `pi/<provider>/<model>` / `google-ai-ultra/<model>` (`google-ai-ultra-external`), and `claude-cli/<model>` / `claude/<model>` (`anthropic-claude`).
- **Direct API-key pools:** `openai/<model>`, `gemini/<model>`, `anthropic/<model>` (API keys hot-reload from `~/.config/anvil-agents/secrets.env` or env vars `OPENAI_API_KEY`, `GEMINI_API_KEY` / `GOOGLE_API_KEY`, `ANTHROPIC_API_KEY`).
- **System One & Local:** `decisions/<model>` / `jev/<model>` for fast routing, and `local/<model>` / `ollama/<model>` (`ANVIL_LOCAL_LLM_URL`, `ANVIL_LOCAL_LLM_MODEL`, or auto-discovered `http://localhost:11434` / `127.0.0.1:11434`).
- **Auth preference & composer overrides:** Set `ANVIL_PRIMARY_AUTH=api_key|oauth` to control OpenAI primary auth order and `OUTBOUND_COMPOSER_MODEL` to pin the outbound composer model. Malformed empty-tail prefixes (e.g. `codex/`, `agy/`) fail fast rather than falling through.

### Project Builder Model Policies (`anvil-projects` / `anvil-runtime`)
Each tracked project enforces fail-closed coding builder policies across install time (`set_builder_harness` / `SetBuilderHarness` / `update_project_builder_model`) and dispatch time:
- **`strict_model_lock`**: Blocks any read-write coding harness or model substitution away from the project's effective target.
- **`coding_min_tier`**: Enforces a minimum intelligence tier floor (`frontier_xhigh`, `frontier_high`, `balanced`, `fast_router`, or `none` to clear) on both permanent baseline updates and temporary overrides while still permitting lateral rotation across healthy harnesses that meet the floor when unlocked.
- **`non_coding_flexible`** (default `true`): Keeps read-only research, reviews, QA triers, and specialists free to use any verified model/tier regardless of `strict_model_lock` or `coding_min_tier`.
- **`TemporaryModelOverride`**: Time-bounded (`temporary_ttl_mins >= 1`, max `10080`) and optionally pool-reset-bounded (`revert_on_pool_reset` validated against `google-ai-ultra`, `anthropic-claude`, `antigravity-3p`, `openai-codex`, `google-ai-ultra-external`) override layered above the project's permanent baseline. Permanent baselines are preserved during fleet auto-evacuation and proactive rebalancing, and overrides auto-revert cleanly on expiry or once the watched pool recovers `>= 60%` headroom.

### Provider Error Classification & Automatic Recovery (`anvil-cli-runtime`)
Observed provider errors are classified deterministically and persisted atomically to `provider-exhaustion.json` so control-plane failover and fleet evacuation share one view:
- **`TransientRateLimit` (2 min cooldown):** HTTP `429` / `529`, rate-limit, and overload errors.
- **`BurstLimit` (15 min cooldown):** Explicit short-window caps (e.g. 5-hour session/usage limits).
- **`HardQuota` (6 hour cooldown):** HTTP `402`, monthly/weekly quota exhaustion, `insufficient_quota`, or depleted credits.
- **`AuthError` (6 hour cooldown, auto-cleared on credential update):** HTTP `401`/`403` auth errors, expired OAuth refresh tokens, or login-required failures; cleared immediately when the pool's credential file changes on disk or any live call succeeds.
