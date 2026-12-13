# anvil-agents

Anvil Agents is a local-first agent harness written in Rust.

This repository was reset to a clean slate from the legacy Go/Kubernetes operator (preserved in git history at `c4fabcd`). Build strictly for the new local-first Rust architecture; do not reintroduce Kubernetes CRDs, Helm charts, or Go runtime scaffolding unless explicitly requested.

## Delivery, Prod Instance & Git Workflow

- **Updates go straight to `master` + live local "prod" refresh by default:** Unless the operator explicitly specifies developing something "on the side" (isolated branch/worktree or test ports), implement changes directly on `master`, verify them locally, commit & push linearly to `master`, and refresh the running local prod (`master`) instance via `./scripts/refresh-prod.sh`. Passing verification is integration approval—do not add an extra PR or merge-approval step.
- **Keep the running prod (`master`) instance decoupled & persistent:**
  - `ubuntu-wsl` runs optimized `--release` binaries installed at `~/.local/bin/anvil-agentd` and `~/.local/bin/anvil-viz-server` plus an immutable Studio UI snapshot at `~/.local/share/anvil-agents/prod/ui/` (managed by `anvil-agentd.service` and `anvil-viz-server.service`), **never** directly from volatile `target/debug/` or dev `dist/`.
  - Persisted storage lives at `~/.local/share/anvil-agentd` (Leader DBs, `node.json`, paired devices, KB, workspaces), `~/.local/share/anvil-viz/recordings` (saved Iso runs), and `/var/lib/anvil-agentd` on `archlinux`. **Never wipe persisted storage during a normal refresh**—only pass `--fresh-start` when explicitly asked to reset state.
  - `./scripts/refresh-prod.sh` atomically rebuilds & swaps the release binaries and UI, restarts the user systemd services, stages the release binary at `/mnt/wsl/anvil-stage/anvil-agentd`, and refreshes the `archlinux` peer when WSL interop is available.
- **No unsolicited PRs or tickets:** Do not open pull requests or create issues/tickets unless explicitly requested.
- **Linear, safe Git hygiene:** Check whether `master` moved before starting and stay current. Preserve unrelated work. Use ordinary linear commits and pushes—never force-push or weaken remote protections.
- **Side work only when explicitly requested:** Keep `master` as the sole local branch by default and never let branches or worktrees pile up. Only spin up a temporary linked worktree when the user specifically asks to work on the side (or genuine parallel isolation is required); place temporary worktrees outside this checkout and outside `HAZYFORGE` (e.g. `~/CodingFiles/_worktrees/anvil-agents/<task>`—never feature-suffixed sibling clones inside `HAZYFORGE`). Fold accepted work back onto `master`, refresh prod, and remove the temporary worktree promptly after verification.
- **Isolated Dev & Destructive-Test Lab (Lenovo / Omarchy Linux):**
  - Never run destructive multi-node tests, `--fresh-start` wipes, or experimental chaos runs against the live WSL/Arch `Main` prod instance (`4177`/`4180`/`4181`).
  - Use `./scripts/anvil-lab.sh` to build on fast WSL and run Bubblewrap-sandboxed (`bwrap`), btrfs-snapshottable multi-node Anvil clusters on `ssh lenovo` (`~/anvil-lab/`, ports `14177+`/`14180+`, isolated PID/UTS/filesystem with host `/home` unmounted):
    - `./scripts/anvil-lab.sh sync [--debug|--release|--from-prod]` — build on WSL and push binaries + Studio UI to Lenovo without touching local prod.
    - `./scripts/anvil-lab.sh up [env] [--nodes 2|3] [--with-llm|--no-llm] [--fresh]` — boot an isolated sandboxed cluster + Studio UI.
    - `./scripts/anvil-lab.sh snapshot <env> <name>` / `restore <env> <name>` / `reset <env>` / `kill-node <env> <node>` / `destroy <env>` — instant btrfs CoW snapshots, chaos failover, and full destructive wipes.
    - `./scripts/anvil-lab.sh tunnel [env] --bg` — forward Lab Studio (`http://127.0.0.1:14177`) and Leader (`http://127.0.0.1:14180`) locally alongside prod (`4177`/`4180`).

## Code & Verification

- Keep one canonical implementation per abstraction in its owning Rust crate.
- Do not introduce legacy connectors, compatibility shims, or fallback bridges unless explicitly asked for backwards compatibility; update interfaces cleanly to current best practices.
- Verify the affected crates and UI/WASM bundles locally (`cargo test`, plus `npm run build:wasm && npm run build` in `apps/excalidraw-bridge` when touching `anvil-iso` or the Studio UI) before integrating into `master` and running `./scripts/refresh-prod.sh`.
