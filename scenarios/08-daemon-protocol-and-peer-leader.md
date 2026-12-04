# 08 — Decoupled Agent Daemon, Multi-Surface Protocol, Mesh Adapters & Peer Leader Failover

**Abstraction:** `anvil-protocol` (pure typed wire envelopes & cursors) + `anvil-runtime` (headless Anvil Agents core runtime + durable `(term, seq)` event log + `MeshNetworkAdapter` + `LeadershipController`) + `anvil-agentd` (dedicated background daemon & CLI, completely separate from `anvild`).
**Goal:** Decouple the live Anvil Agents runtime from any single UI so mobile apps (chat slice), TUIs, desktop apps, CLIs, and Iso Studio can attach/detach freely—while building symmetric peer daemons with an elected leader over pluggable mesh networks (**NetBird**, **Tailscale**, **Static/LAN**) so if one host goes down, surviving peers keep going with what they have left.

---

## Core Architectural Decisions

1. **Dedicated clean-slate daemon (`anvil-agentd`), separate from `anvild`:**
   - `anvild` is a deterministic command-execution daemon; `anvil-agentd` is an asynchronous, conversational, stateful agent runtime daemon with mailbox/stream semantics.
2. **Decoupled runtime first:**
   - Headless core (`MessageIngress`, `BurstPipeline`, `ProjectRegistry`, `OutboundChatBus`, `WorkerRegistry`, checkpoint/floor loops, SQLite + Markdown KB) lives in `anvil-runtime` with zero UI/Axum/simulation coupling.
   - `anvil-viz-server` / Iso Studio attaches to `anvil-agentd` as a client for live sessions while keeping demo simulations and `/api/reset` strictly isolated.
3. **Symmetric peers with an elected leader:**
   - Every host runs the same `anvil-agentd` binary and holds a persistent `NodeId` plus local SQLite/KB state.
   - Single-host mode is a 1-node cluster where the local node is automatically `Leader { term: 1 }`.
   - In multi-host mode, one peer is elected Leader (`term`), followers replicate `(term, seq)` events + snapshots locally, and client requests sent to a Follower transparently forward to the Leader.
   - If the Leader goes down, a surviving peer promotes itself (`term + 1`) and continues running with all replicated chat history, project stacks, KB, and local workspaces—marking projects bound solely to the offline peer as `host_offline` (paused cleanly, still queueable/reorganizable) until that host returns.
4. **Swappable mesh overlay network adapters (`MeshNetworkAdapter`):**
   - Clean trait supporting **NetBird** (`netbird status --json`), **Tailscale** (`tailscale status --json`), **Static/LAN** endpoints, and **Auto** probing (NetBird → Tailscale → Static).
   - Cryptographic bearer/cluster tokens are always enforced regardless of mesh transport (defense in depth).

---

## Scenarios

### S8.1 — Background Daemon Lifecycle & Local UDS Message Passing
- **Given:** `anvil-agentd` running headless in the background with a durable `<data_dir>` and Unix Domain Socket (`daemon.sock`, mode `0600`).
- **Action:** A local CLI/TUI connects over UDS, sends `"status check on hazy-trade"`, disconnects immediately, then reconnects 5 minutes later with `since: EventCursor { term, seq }`.
- **Expected:**
  - Raw message lands durably in `HistoryStore` and emits a `DaemonEventEnvelope` stamped with `(term, seq, origin_node)`.
  - Repeated sends with the same `idempotency_key` return the cached response without duplicating messages or work items.
  - Reconnecting with `since` replays all missed events in exact `(term, seq)` order before transitioning seamlessly to live push.

### S8.2 — Topic-Filtered Multi-Surface Subscriptions (Mobile Chat Slice vs. TUI vs. Studio)
- **Given:** Three simultaneous clients connected to the same daemon:
  1. Mobile app subscribed ONLY to `topics: [Chat]`
  2. TUI subscribed to `topics: [Chat, Projects, Builder]`
  3. Iso Studio subscribed to `topics: [Chat, Projects, Builder, Cluster, Viz]`
- **Expected:**
  - High-frequency `Viz` / raw harness telemetry frames reach Studio ONLY and never waste mobile battery/bandwidth.
  - Composed [`OutboundDelivery`] replies, inline `ChatWidget` queue receipts, blockers, and questions (`requires_reply = true`) stream to all three surfaces in real time and persist to the durable chat timeline.
  - Mobile app can paginate `GET /v1/chat/timeline` and query `GET /v1/chat/pending` (unanswered questions/blockers) after being offline for hours.

### S8.3 — Device Pairing, Scoped Bearer Tokens & Notification Hooks
- **Given:** Daemon HTTP/WS listener bound to a NetBird or Tailscale mesh address (or localhost).
- **Action:**
  1. Local operator runs `anvil-agentd pair --label "iPhone" --surface mobile` over trusted UDS to mint a short-lived one-time pairing code.
  2. Mobile client calls `POST /v1/pair/claim` with the pairing code and receives a persistent bearer token.
  3. Mobile client authenticates `/v1/ws` and `/v1/chat/timeline` with that token.
  4. Operator revokes the device (`anvil-agentd devices revoke <id>`).
- **Expected:**
  - Pairing code is single-use and expires after TTL.
  - Token hash (SHA-256) is stored in SQLite; raw token is never persisted in plaintext.
  - Revoked tokens are immediately rejected with `401 Unauthorized`.
  - Registered notification hooks (webhook URL or local command) fire asynchronously when a `Blocker` or `Question` arrives on the Output Bus.

### S8.4 — Pluggable Mesh Network Adapters (NetBird, Tailscale, Static, Auto)
- **Given:** `MeshNetworkAdapter` trait with `NetBirdMeshAdapter`, `TailscaleMeshAdapter`, `StaticMeshAdapter`, and `AutoMeshAdapter`.
- **Expected:**
  - `NetBirdMeshAdapter` parses `netbird status --json` (self IP/FQDN + peers) cleanly and builds peer endpoint URLs without requiring manual IP maintenance.
  - `TailscaleMeshAdapter` parses `tailscale status --json` (self IP/MagicDNS + peers) identically behind the same trait.
  - `AutoMeshAdapter` prefers NetBird, falls back to Tailscale, then Static/LAN cleanly without failing when neither CLI is installed.
  - Incoming peer requests report mesh trust metadata while still requiring the shared cluster token.

### S8.5 — Symmetric Peer Mesh, Follower Forwarding & Leader Failover
- **Given:** Two (or three) `anvil-agentd` peers (`node-a`, `node-b`) with separate data dirs and local workspaces (`proj-a` on `node-a`, `proj-b` on `node-b`).
- **Action:**
  1. Peers connect and elect one Leader (say `node-a`, `term = 1`).
  2. A client sends messages and registers `proj-a` + `proj-b` + KB docs against Follower `node-b`.
  3. `node-b` transparently forwards mutations to Leader `node-a` and replicates `(term, seq)` events + state into `node-b`'s local SQLite + KB.
  4. **Kill Leader `node-a` abruptly.**
- **Expected:**
  - `node-b` detects heartbeat timeout, promotes itself to `Leader { term: 2 }` (under `availability` failover policy for 2-node clusters, or quorum for 3+ nodes).
  - All prior chat history, project stacks, and Markdown KB docs are immediately intact on `node-b`.
  - `proj-b` (workspace bound to `node-b`) remains `online` and executable.
  - `proj-a` (workspace bound to offline `node-a`) transitions cleanly to `host_offline`: automated builder dispatch pauses gracefully instead of erroring, while chat Q&A, KB edits, and task queueing continue normally.
  - When `node-a` restarts, it discovers `term = 2`, rejoins as Follower, catches up all events written during its outage, and `proj-a` returns to `online`.

### S8.6 — Zero-Degradation Studio Attachment
- **Given:** `anvil-viz-server` started with `ANVIL_DAEMON_URL` (or `ANVIL_DAEMON_SOCKET`) pointing at a live background `anvil-agentd`.
- **Expected:**
  - Studio streams live state/events from `anvil-agentd` and sends messages through it.
  - When started without `ANVIL_DAEMON_URL`, `anvil-viz-server` continues running its standalone/simulation mode with 100% backwards compatibility and zero regressions to existing tests or WASM/UI builds.
