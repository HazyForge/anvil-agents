# 06 — Project Floor Execution, Live Steer/Cancel & Pluggable `+` Agent Socket

**Abstraction:** `ProjectWorkerPool` + `ProjectAgent` + `AgentRegistry` (`agent` block + dashed `+` empty socket on the purple project floor), backed by the imported bare `harness` primitive (`Harness`, `Hook`, `Tool`, `Plugin`, `SessionStore`, streaming `HarnessEvent`s).
**Goal:** Run serialized per-project execution stacks (parallel across projects), honor live mid-run steering & cancellation inside `harness`'s turn loop, and support plugging multiple specialized agents/harnesses into a project's `+` socket.

---

## Real Evidence From Your Messages

1. **Live mid-run tool / approach redirect (`hazy-trade`, `hazy-trade-next`):**
   - `"stop using chrome ans start using cli to see wtf happened"`
   - `"make sure to test it inside browseros Instead of in codex app"`
   - `"no dont use that skill"` (`scout`)
   - `"use the swiftui expert skill"` (`calendar`)
2. **Emergency mid-run abort / stop (`hazy-trade`):**
   - `"stop something is looping and selling what is going onnn ???"`
   - `"ok stop doing grok review for the remiander"`
3. **Mid-run stop + structured handoff to a DIFFERENT agent (`+` socket!):**
   - `"give me a handoff task and stop"` (`hazy-trade`, iOS remote)
   - `"ok just stop and then give me a prompt to continue in different agent, so I can resume there and test with at least 2 in parallel please with openai on 5.6 luna medium"` (`hazy-trade`)
   - `"you need to have an astra agent work on a new schematic. for our needs, and then use a luna agent to help clean the groups up"` (`HARDWARE`)
4. **Explicit expectation of a bare local harness driving MCP + tools:**
   - `"well I would need a harness that could drive that mcp it should be easy I believe for any basic harness with some context. and a decent model"` (`scout`)
   - `"yes I should be able to swap jev adapter style with something like openai"` (`scout`)

---

## Scenarios

### S6.1 — Serialized Within One Project, Parallel Across Projects
- **Given:**
  - `hazy-trade` receives `wi-1` and `wi-2`.
  - `hazy-chat` simultaneously receives `wi-1`.
- **Expected:**
  - `hazy-trade`'s `wi-1` and `hazy-chat`'s `wi-1` execute **concurrently** (overlap in wall-clock time).
  - `hazy-trade`'s `wi-2` stays `Queued` until `hazy-trade`'s `wi-1` reaches a terminal state (`Completed` / `Cancelled` / `Failed`), then starts automatically.

### S6.2 — Live Mid-Run Steering Injection Inside Bare `Harness` Turn Loop
- **Given:** `hazy-trade` `wi-1` is actively running a multi-turn `Harness` tool loop (currently in Turn 1 running a browser/inspection tool).
- **Input:** User sends `"stop using chrome ans start using cli to see wtf happened"` → `hazy-trade` coordinator issues `SteerActive(wi-1)`.
- **Expected:**
  - Steering note persists on `wi-1` in `Store` and pushes over `AgentControlHandle::steer(...)`.
  - Before Turn 2 calls the model, `LiveControlHook::before_model` drains the steer channel and appends `[LIVE STEER DIRECTIVE]: stop using chrome ans start using cli to see wtf happened` directly into `ModelRequest.messages`.
  - Turn 2 sees the directive and pivots to CLI tools without aborting or losing Turn 1's findings.

### S6.3 — Immediate Mid-Run Cancellation
- **Given:** `hazy-trade` `wi-1` is actively running (either awaiting model HTTP stream or about to execute a tool).
- **Input:** `"stop something is looping and selling what is going onnn ???"` → coordinator issues `CancelWork(wi-1)`.
- **Expected:**
  - `AgentControlHandle::cancel()` trips immediately:
    - If awaiting stream/model, `tokio::select!` aborts the in-flight run immediately.
    - If between turns or before a tool call, `LiveControlHook::before_model` / `before_tool` returns `Abort`.
  - `wi-1` transitions to `WorkItemStatus::Cancelled` with reason preserved; `WorkCancelled` event streams to the user.
  - If `wi-2` is queued behind it, lane advances cleanly (or stays idle if queue is empty).

### S6.4 — Pluggable `+` Agent Socket & Multi-Agent Handoff With Separate Session Histories
- **Given:** `AgentRegistry` has two agents registered on Project `scout`:
  - `default` (builder/coder `HarnessProjectAgent`)
  - `reviewer` (plugged into the `+` socket — e.g. different model/system prompt/MCP tools, mirroring your `"astra agent ... and then use a luna agent"` and `"continue in different agent"` workflows)
- **Input:**
  1. `wi-1` runs on `agent = "default"`, reads workspace files and writes `scout/kb/playbook.md`.
  2. `wi-2` runs on `agent = "reviewer"`, reads `scout/kb/playbook.md` via `kb_read` and writes `scout/kb/review.md`.
- **Expected:**
  - Both agents collaborate through the shared project `.md` KB plinth and Git repo.
  - SQLite persists **independent** per-harness session histories (`scout:default` and `scout:reviewer`) via `ScopedHarnessSessionStore` implementing `harness_core::SessionStore` — neither agent's raw message transcript overwrites the other's.

### S6.5 — Real-Time Streaming Events & MCP Tool Proxy Composition
- **Given:** A `HarnessProjectAgent` mounts both built-in project plinth tools (`kb_list`, `kb_read`, `kb_write`, `kb_search`, `git_log`, `fs_list`, `fs_read`) AND a `harness-mcp` `McpClient` plugin.
- **Expected:**
  - Model text deltas stream live as `OrchestratorEvent::AgentDelta`.
  - Tool start, live progress (`ctx.emit_tool_progress`), and completion stream as `OrchestratorEvent::AgentToolActivity`.
  - Sandboxed `fs_list` / `fs_read` strictly reject any path escaping `project.repo_path` (`../`).
