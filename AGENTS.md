# anvil-agents

Anvil Agents is a local-first agent harness written in Rust.

This repository was reset to a clean slate from the legacy Go/Kubernetes operator (preserved in git history at `c4fabcd`). Build strictly for the new local-first Rust architecture; do not reintroduce Kubernetes CRDs, Helm charts, or Go runtime scaffolding unless explicitly requested.

## Delivery, Prod Instance & Git Workflow

- **Updates go straight to `master` + live local "prod" refresh by default:** Unless the operator explicitly specifies developing something "on the side" (isolated branch/worktree or test ports), implement changes directly on `master`, verify them locally, commit & push linearly to `master`, and refresh the running local prod (`master`) instance via `./scripts/refresh-prod.sh`. Passing verification is integration approval—do not add an extra PR or merge-approval step.
- **Keep the running prod (`master`) instance decoupled & persistent:**
  - `ubuntu-wsl` runs optimized `--release` binaries installed at `~/.local/bin/anvil-agentd` and `~/.local/bin/anvil-viz-server` plus an immutable Studio UI snapshot at `~/.local/share/anvil-agents/prod/ui/` (managed by `anvil-agentd.service` and `anvil-viz-server.service`), **never** directly from volatile `target/debug/` or dev `dist/`.
  - Persisted storage lives at `~/.local/share/anvil-agentd` (Leader DBs, `node.json`, paired devices, KB, workspaces), `~/.local/share/anvil-viz/recordings` (saved Iso runs), and `/var/lib/anvil-agentd` on `archlinux`. **Never wipe persisted storage during a normal refresh**—only pass `--fresh-start` when explicitly asked to reset state.
  - `./scripts/refresh-prod.sh` atomically rebuilds, backs up `.prev` artifacts, swaps the release binaries and UI, restarts the user systemd services with health verification (automatically rolling back to `.prev` if health checks fail, or manually via `--rollback`), stages the release binary at `/mnt/wsl/anvil-stage/anvil-agentd`, and refreshes the `archlinux` peer when WSL interop is available. When invoked from inside `anvil-agentd.service`'s cgroup (e.g. by an Anvil builder working on `anvil-agents`), builds run synchronously and the swap/restart automatically detaches into a transient `anvil-prod-refresh.service` unit after a short grace delay so the restart completes cleanly and prod recovers immediately.
  - **Always rebuild & reinstall Anvil Desktop when updated:** `./scripts/refresh-prod.sh` does **not** rebuild the native Windows desktop app. Whenever changes touch `apps/anvil-desktop` (or `crates/anvil-protocol` for desktop features) or the operator asks to update the desktop app, rebuild, reinstall (`%LOCALAPPDATA%\Programs\AnvilAgentsDesktop\anvil-desktop.exe`), and relaunch it via Windows PowerShell interop (`powershell.exe -NoProfile -NonInteractive -InputFormat None -ExecutionPolicy Bypass -File "$(wslpath -w scripts/build-desktop.ps1)" -Launch < /dev/null`) instead of leaving an older installed binary behind.
- **No unsolicited PRs or tickets:** Do not open pull requests or create issues/tickets unless explicitly requested.
- **Linear, safe Git hygiene:** Check whether `master` moved before starting and stay current. Preserve unrelated work. Use ordinary linear commits and pushes—never force-push or weaken remote protections.
- **Side work only when explicitly requested:** Keep `master` as the sole local branch by default and never let branches or worktrees pile up. Only spin up a temporary linked worktree when the user specifically asks to work on the side (or genuine parallel isolation is required); place temporary worktrees outside this checkout and outside `HAZYFORGE` (e.g. `~/CodingFiles/_worktrees/anvil-agents/<task>`—never feature-suffixed sibling clones inside `HAZYFORGE`). Fold accepted work back onto `master`, refresh prod, and remove the temporary worktree promptly after verification.

## Code & Verification

- Keep one canonical implementation per abstraction in its owning Rust crate.
- Do not introduce legacy connectors, compatibility shims, or fallback bridges unless explicitly asked for backwards compatibility; update interfaces cleanly to current best practices.
- Verify the affected crates and UI/WASM bundles locally (`cargo test`, plus `npm run build:wasm && npm run build` in `apps/excalidraw-bridge` when touching `anvil-iso` or the Studio UI) before integrating into `master` and running `./scripts/refresh-prod.sh`.
