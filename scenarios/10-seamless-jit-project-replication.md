# Scenario 10 — Seamless Just-In-Time Peer-to-Peer Project Replication

**Goal:** Make projects move effortlessly across cluster nodes (`ubuntu-wsl`, `archlinux`, `mac-studio`) without manual `git push`/`git clone`, external GitHub/Forgejo auth, or unnecessary eager disk mirroring—preserving both clean git history and uncommitted dirty edits across handoffs.

## Architectural Contract

1. **Direct Peer-to-Peer Git Bundle Transport (`/v1/peer/repo/{state,export,apply}`):**
   - Authenticated by `x-anvil-cluster-token`, works out-of-the-box for brand-new scratch repos, private repos without shared remotes, and unpushed local branches.
   - Negotiates `known_oids` from the target node first so repeat syncs send tiny incremental delta bundles (or `0 bytes` when already up-to-date).
   - Supports all three topologies transparently via `PeerMeshManager`: Local → Remote, Remote → Local, and Remote A → Remote B.

2. **Just-In-Time (JIT) Only — Zero Eager Disk Bloat:**
   - Control-plane metadata (`Project`, stacks, leases, Markdown KB, `ScheduledTask`, `AgentProfile`, and canonicalized host IDs) replicates continuously across cluster peers.
   - Actual git repository code is **only** cloned/synced onto a peer when work targets that node (via explicit `target_worker`, `Auto` capability placement like iOS → macOS, `anvil-agentd sync`, or Studio's `Sync → <node>` action).

3. **Transparent Dirty Working-Tree Handoff (Zero WIP Commits):**
   - Before bundling, `export_local_repo_bundle` captures tracked edits, tracked deletions, and untracked non-ignored files into a private ref (`refs/anvil/sync/<node>`) using an isolated temporary `GIT_INDEX_FILE`.
   - The source repo's `HEAD`, `.git/index`, and working tree are **never** mutated, and `.gitignore`d build caches (`target/`, `node_modules/`, `DerivedData/`) are excluded from transfer and preserved locally on both nodes.
   - On the target node, `apply_local_repo_bundle` checks out the exact branch/`HEAD`, materializes the dirty tree via `git read-tree --reset -u` + `git reset --mixed <HEAD>`, leaving clean working-tree edits with **zero WIP commits** in `git log`.

4. **Automatic JIT Handoff & Offline-Source Failover:**
   - When `Project Manager` dispatches (`feed_builder`) to a node different from `project.properties.git_repo.worker_id`, `dispatch_to_builder` automatically runs JIT replication, records both nodes in `project.properties.workspace_replicas`, and promotes the target binding before launching the builder.
   - If the previous primary host is offline while the target node already holds a verified replica in `workspace_replicas`, Anvil resumes smoothly from that replica instead of blocking.

## Acceptance Scenarios

- **S10.1 — JIT Handoff with Dirty Edits (`ubuntu-wsl` → `archlinux` → `ubuntu-wsl`):**
  - Project starts on `ubuntu-wsl` with committed code + modified tracked file + untracked file + `.gitignore`d `target/wsl_cache.bin`.
  - Before targeting `archlinux`, `archlinux` has zero workspace directory on disk while holding replicated metadata (`Project`, `ScheduledTask`, `AgentProfile`) pointing to canonical `node-wsl` (never ambiguous `"local"`).
  - Syncing to `archlinux` transfers a portable bundle, restores all dirty edits cleanly with 1 commit in `git log`, omits `target/wsl_cache.bin`, and records both replicas in `ProjectOverviewDto.replicas`.
  - Unchanged repeat sync transfers `0 B`.
  - Committing + adding a dirty file on `archlinux` and syncing back uses an incremental delta bundle, lands cleanly on `ubuntu-wsl`, and keeps `target/wsl_cache.bin` intact.
- **S10.2 — Unborn & Empty Scratch Repos:**
  - Fresh `git init` repos with 0 commits (both empty and with initial untracked files) replicate cleanly without fabricating fake commits on target.
