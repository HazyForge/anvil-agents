# Anvil Agents — Scenario Suite (Evidence-Backed)

This suite defines the behavioral scenarios for Anvil Agents, organized **one abstraction at a time** so each layer of the architecture can be designed, implemented, and verified independently before moving to the next.

## Evidence Corpus Summary

Every scenario below is grounded in real, sanitized verbatim software-workflow utterances extracted from local ChatGPT / Codex desktop and iOS-remote sessions on this workstation:

- **Extracted corpus:** `10,256` user messages across `1,696` threads (`1,103` multi-turn threads), spanning `2026-05-25` through `2026-12-02`
- **Surfaces covered:** ChatGPT/Codex Desktop (`2,488`), ChatGPT iOS remote (`1,409`), Codex TUI/CLI (`3,885`), IDE/VSCode (`1,623`), plus Windows desktop threads (`1,020`)
- **Observed empirical traits that shape our abstractions:**
  - **427 rapid burst pairs** (`<= 45s` between consecutive user messages), including immediate self-corrections (`script` → `skill`), typo fixes (`I meant *`), and follow-up constraints.
  - **383 voice-dictated / run-on utterances** with informal punctuation, typos (`instannces`, `whatver`, `destop`, `slogo`), and multiple embedded asks in one paragraph.
  - **539 multi-clause messages** mixing read-only questions, bug fixes, KB updates, and execution triggers in a single message.
  - **392 cross-project mentions**, including frequent **style-reference traps** where Project B is mentioned only as a design reference while the work belongs solely to Project A (`"in the same style of hazy chat I need a hazy trade icon"`).
  - **379 mid-run steer / stop / cancel messages** redirecting active work (`"wait this should not be an aster simulator..."`, `"stop using chrome ans start using cli..."`, `"give me a handoff task and stop"`).
  - **224 short, context-dependent or ambiguous utterances** (`"deployed too ?"`, `"but make it look left"`, `"another"`, `"use 1"`, `"Oops keep goin"`, `"is this live data ?"`).
  - **Active multi-project juggling** across `hazy-trade`, `anvil-primaris`, `hazy-chat`, `anvil-agents`, `hazy-monitoring`, `scout`, `calendar`, `socialmedia-poster`, `hazy-sites`, and `HARDWARE`.

> **Note on cloud-only Dot / `chatgpt.com` chats:** Local `.codex/sessions` captures the ChatGPT/Codex desktop app, iOS remote control, and CLI transcripts. Any separate cloud-only conversations hosted exclusively on `chatgpt.com` (not synced to local `.codex/sessions`) can be merged in once exported (`conversations.json`) or accessed via a signed-in browser session.

## Build Order (Abstraction by Abstraction)

| Order | Abstraction | Diagram Component | Scenario Spec |
| :--- | :--- | :--- | :--- |
| **1** | Burst Window & History Stack | Timer + Orange Crate → Blue `history stack` | [01-burst-and-history-stack.md](01-burst-and-history-stack.md) |
| **2** | Context-Aware Cutter & Categorizer | Orange Cutter + Categorizer + LLM Adapter Socket (`clauses + metadata`) | [02-cutter-and-categorizer.md](02-cutter-and-categorizer.md) |
| **3** | Deterministic Turntable Router | Black Circular Turntable (`plain code`, no LLM) | [03-deterministic-router.md](03-deterministic-router.md) |
| **4** | Unsure (`?`) Deep Lookback & Ask-User | Orange `?` Belt → Lens + Purple KB Stack → Return Belt / Phone Confirmation Card | [04-unsure-deep-lookback-and-clarify.md](04-unsure-deep-lookback-and-clarify.md) |
| **5** | Scoped Lane Coordinators & Fluff Bin | `A only` / `B only` / `general` Machines + Fluff Bin | [05-scoped-lane-coordinators-and-fluff-bin.md](05-scoped-lane-coordinators-and-fluff-bin.md) |
| **6** | Project Execution, Live Steer/Cancel & `+` Agents | Project Floor (`agent` + `+` empty socket) + Serialized Stack | [06-project-execution-steer-cancel-and-agents.md](06-project-execution-steer-cancel-and-agents.md) |
| **7** | Project Storage Plinth & Durability | DB Adapter (SQLite), Local `.md` KB, Git Log, Per-Harness Sessions | [07-project-plinth-kb-git-and-durability.md](07-project-plinth-kb-git-and-durability.md) |
| **8** | Decoupled Agent Daemon, Protocol, Mesh & Peer Leader | `anvil-protocol` + `anvil-runtime` + `anvil-agentd` (UDS/WS, NetBird/Tailscale, Elected Leader) | [08-daemon-protocol-and-peer-leader.md](08-daemon-protocol-and-peer-leader.md) |
| **9** | System Ops Primitive Gate & Capability-Aware Node Placement | `lane_ops` (`SystemOpsTool`) + `NodePlatform` Probing + Smooth `Auto` Machine Routing (e.g. iOS → Mac) | [09-system-ops-gate-and-node-capabilities.md](09-system-ops-gate-and-node-capabilities.md) |
| **10** | Seamless JIT Peer-to-Peer Project Replication | Incremental Git Bundle Mesh Sync (`/v1/peer/repo/*`) + Dirty-Tree Sync Ref + Multi-Node Replicas | [10-seamless-jit-project-replication.md](10-seamless-jit-project-replication.md) |
| **11** | System Ops Browser & CUA Provisioning + Live Browser Handoff | `lane_ops` (`install_browser_stack`, `run_browser_cua`, `browser_handoff`) + Hybrid BrowserOS neo & `cua-driver` MCP + Studio/Mobile Takeover | [11-browser-cua-and-live-handoff.md](11-browser-cua-and-live-handoff.md) |

## Design Invariants Across All Scenarios

1. **Every raw user message lands in `history stack` immediately** — before burst coalescing, cutting, or routing can drop or rewrite it.
2. **Fast path stays cheap; deep context is on-demand** — clear clauses skip deep history and full KB reads; only `?` clauses pay for deep lookback.
3. **Turntable routing is 100% deterministic code** — no LLM ever routes directly onto an execution queue without passing through plain-code validation.
4. **Project coordinators are strictly isolated** — `A only` never sees Project B's clauses, KB, or active stack.
5. **Mutating work is serialized per project, parallel across projects** — read-only `general` (`Q`) and status checks never block behind an active coding agent.
6. **Storage and models are swappable adapters** — SQLite DB, local `.md` KB files, Git log reader, classifier/LLM sockets, and project worker agents sit behind clean traits built on the bare `harness` primitive.
