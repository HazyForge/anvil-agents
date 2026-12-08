# 09 — System Ops Primitive Gate & Capability-Aware Node Placement

**Abstraction:** `SystemOps` primitive agent gate (`ClauseSubject::SystemOps` + `HarnessFactoryId::SystemOps` + `SystemOpsTool` 8-tool catalog + `HarnessSystemOpsAgent` + `PeerOpsPort` + `lane_ops` Iso station) paired with automatic `NodePlatform` capability probing (`os`, `arch`, `environment`, `capabilities`) and deterministic `resolve_node_placement`.
**Goal:** Give chat messages about Anvil Agents' own internal configuration, mesh/cluster debugging, and connecting other nodes (e.g. `archlinux`, `mac-studio`) a dedicated tool-calling primitive gate separate from user projects and conceptual Q&A—while keeping everyday work smooth and machine-free by default (`Auto` capability-aware placement, e.g. iOS/Xcode automatically routes to macOS or clearly explains when no Mac node is connected).

---

## Core Architectural Invariants

1. **Dedicated `SystemOps` Primitive Gate (`lane_ops`), Strictly Separated from `Project` and `General`:**
   - Internal daemon/mesh/node questions and actions (`"why isn't archlinux showing up?"`, `"connect 100.78.10.5:4180"`, `"set burst window to 2.5s"`, `"which connected nodes can build iOS?"`) route through `router_splitter` (`OPS` exit) to `lane_ops`.
   - `General` (`Q` lane) stays fast, 0-tool, read-only conceptual & cross-project Q&A.
   - `Project` routes strictly to isolated Project Manager floors; mixed messages (e.g. checking `archlinux` connectivity + queuing a task on `hazy-trade`) split cleanly into separate ordered clauses.
   - Zero secret leakage: System Ops tools report `cluster_token_configured: bool` and generate join commands with `$ANVIL_CLUSTER_TOKEN`, never printing raw secrets.

2. **Self-Advertising Node Platforms & Capabilities Across the Mesh:**
   - Every `anvil-agentd` probes its local OS (`linux`, `macos`, `windows`), arch (`x86_64`, `aarch64`), environment (`wsl`, `archlinux`, `ubuntu`, `macos`), and toolchains (`ios`, `xcode`, `ios-simulator`, `swift`, `fastlane`, `rust`, `node`, `python`, `docker`, `gpu`/`cuda`, `android`) at startup and merges operator `--capability` / `ANVIL_NODE_CAPABILITIES` / persisted tags.
   - Platforms replicate over leader/follower heartbeats (`PeerInfo.platform`, `ClusterStatus.self_platform`), `WorkerRegistry::list_worker_hosts`, `GlobalProjectContext.nodes`, `MobileWorkerHost`, Studio Chat, and Iso Topology.

3. **Smooth Experience by Default (`Auto`), Transparent Targeting When Wanted:**
   - Chat interfaces (Studio Chat, Mobile PWA `/mobile`, iOS SwiftUI, CLI) default to **`Auto`** so users never have to think about machines for normal work, while displaying every cluster node (e.g. `ubuntu-wsl`, `archlinux`, `mac-studio`) with live online status and concise capability badges (`wsl`, `arch`, `mac·ios`) so users can click to target a specific node anytime.
   - Deterministic `resolve_node_placement`:
     - Platform-locked workloads (e.g. iOS / Xcode / SwiftUI / TestFlight -> `["macos", "ios"]`) automatically select an online `macos` node in `Auto` mode.
     - If NO online node satisfies a hard platform constraint (e.g. iOS requested when only `ubuntu-wsl` and `archlinux` are online), Anvil refuses to blindly run iOS builds on Linux and clearly tells the user in Chat—offering to connect a Mac node via System Ops or work on cross-platform parts on Linux.
     - Explicit user overrides (`archlinux` chip or `"on archlinux"`) are honored (with a clear warning if the chosen host lacks a hard inferred capability).

---

## Scenarios

### S9.1 — Debugging & Connecting `archlinux` From Chat (`SystemOps` Gate)
- **Given:** `ubuntu-wsl` running as Leader and `archlinux` running on the mesh (not yet connected or newly reachable).
- **Action:** User chats `"why isn't archlinux showing up? connect http://100.78.10.5:4180"`.
- **Expected:**
  - Categorizer emits `subject_kind = "system_ops"` (never `new_project` for `"archlinux"`).
  - `HarnessSystemOpsAgent` invokes `diagnose_node_connection` / `connect_peer_node`, persists the peer, sends an immediate heartbeat, registers `RemotePeerWorkerAdapter` proxies with `archlinux`'s platform & harnesses, and emits `PeerStatusChanged`.
  - Studio Chat (`cluster_updated`), Mobile Chat (`available_workers`), and `GlobalProjectContext.nodes` immediately show `archlinux` online & targetable.

### S9.2 — Smooth Auto-Placement for iOS on Mac vs. Clear Block Without Mac
- **Given (Case A):** Online nodes `[ubuntu-wsl (linux/wsl), archlinux (linux/archlinux), mac-studio (macos + ios/xcode)]`, Chat on `Auto`.
- **Action:** User asks to build a SwiftUI iOS app without mentioning any machine.
- **Expected:** `resolve_node_placement` returns `AutoMatched { node: mac-studio, required_capabilities: ["macos", "ios"] }` and the Project Manager targets `mac-studio` seamlessly.
- **Given (Case B):** Online nodes `[ubuntu-wsl, archlinux]` (no Mac online).
- **Expected:** `resolve_node_placement` returns `UnsatisfiedRequirement` explaining that iOS/Xcode builds require a macOS node; Project Manager does NOT initialize an iOS build on Linux and explains the options clearly in Chat.

### S9.3 — Live Internal Configuration via `SystemOps` Gate
- **Action:** User chats `"show my burst window and change quiet window to 2500ms"`.
- **Expected:** Routes to `lane_ops`, invokes `inspect_runtime_config` and `update_runtime_config`, updates live `BurstConfig`, emits `BurstConfigUpdated`, and confirms in Chat via Outbound Chat Bus.
