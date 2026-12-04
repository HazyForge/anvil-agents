# anvil-agents

Anvil Agents is a local-first agent harness written in Rust.

This repository was reset to a clean slate from the legacy Go/Kubernetes operator (preserved in git history at `c4fabcd`). Build strictly for the new local-first Rust architecture; do not reintroduce Kubernetes CRDs, Helm charts, or Go runtime scaffolding unless explicitly requested.

## Delivery & Git Workflow

- **Stay on `master`:** Treat this canonical checkout (`HAZYFORGE/anvil-agents`) on `master` as the default workspace. Implement operator-authorized changes, verify them locally, and integrate directly into `master` once the relevant tests/builds pass. Passing verification is integration approval—do not add an extra PR or merge-approval step.
- **No unsolicited PRs or tickets:** Do not open pull requests or create issues/tickets unless explicitly requested.
- **Linear, safe Git hygiene:** Check whether `master` moved before starting and stay current. Preserve unrelated work. Use ordinary linear commits and pushes—never force-push or weaken remote protections.
- **Keep worktrees minimal and short-lived:** Work directly on `master` by default and never let worktrees pile up. Only spin up a temporary linked worktree when genuine parallel isolation is required; place temporary worktrees outside this checkout and outside `HAZYFORGE` (e.g. `~/CodingFiles/_worktrees/anvil-agents/<task>`—never feature-suffixed sibling clones inside `HAZYFORGE`). Fold accepted work back onto `master` and remove the temporary worktree promptly after verification.

## Code & Verification

- Keep one canonical implementation per abstraction in its owning Rust crate.
- Do not introduce legacy connectors, compatibility shims, or fallback bridges unless explicitly asked for backwards compatibility; update interfaces cleanly to current best practices.
- Verify the affected crates and UI/WASM bundles locally (`cargo test`, plus `npm run build:wasm && npm run build` in `apps/excalidraw-bridge` when touching `anvil-iso` or the Studio UI) before integrating into `master`.
