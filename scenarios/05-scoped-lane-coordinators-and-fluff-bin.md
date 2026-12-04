# 05 — Scoped Lane Coordinators (`A only`, `B only`, `general`) & Fluff Bin

**Abstraction:** `LaneCoordinator` (`A only`, `B only`, `general` machines + fluff bin).
**Diagram Callout:** *"address request in comparison to active work if any. Decide to queue work. Or Steer direction. This is similar to the thing most harnesses do by breaking down work within a chat. We do the same thing to coordinate work at high level."*
**Goal:** Give each project lane a strictly isolated coordinator that compares incoming clauses against that project's active/queued stack and decides cleanly between `AnswerDirectly`, `QueueWork`, `SteerActive`, `AmendQueued`, `CancelWork`, or `DropFluff`.

---

## Real Evidence From Your Messages

1. **Pure fluff / typo'd acknowledgments / accidental interrupts (Fluff Bin):**
   - `"Ok"` (`calendar`)
   - `"Thabks"` (`iOS remote`)
   - `"Oops keep goin"` (`hazy-trade-next` — must NOT cancel or queue a job!)
   - `"Uh it it's fine then"` (`hazy-trade`)
2. **Live steering direction against active work (`SteerActive`):**
   - `"wait this should not be an aster simulator. this is for any venue we cnnect"` (`hazy-trade`)
   - `"i do actually wanna see the entries on screen though away from modal the modeal is for config"` (`hazy-trade`)
   - `"only design though"` (`hazy-trade-next` — constrains active work to design-only!)
   - `"make sure to test it inside browseros Instead of in codex app"` (`hazy-trade-next`)
   - `"no dont port it worked in browser I would rather keep webpu"` (`hazy-trade`)
   - `"im saying code instead of controlling browser"` (`HARDWARE`)
   - `"so I thin accumulate should be the default and remove linked pockets option completely and in the accumulate we can essentaillly link it with a short and long  we need to unify that experience instead of porividing 2 different ways"` (`hazy-trade-next`)
3. **Fast read-only status / KB questions (`AnswerDirectly`, never blocked behind active worker):**
   - `"is the legacy codebase renamed and hazy-trade-next moved to \"hazy-trade\" yet ?"` (`hazy-trade`)
   - `"What's the status of this right now? What happened the first time that was not working?"` (`hazy-trade`)
   - `"seems like the scout. is offline or returning 500"` / `"sometimes I see the scout scraping reddit posts. not sure when that happens"` (`scout`)
   - `"How is it possible to get this application on Apple TV and set it as the sort of screensaver, if that's even possible?"` (`calendar`, iOS remote)
4. **Distinct follow-up work (`QueueWork` behind active item):**
   - `"I also want to see the candle history above and the ability to have multiple windows with the different timeframes for the individual live candles."` (`hazy-trade`)
   - `"also why does the top have no clips ? I feel we should add that for quick release"` (`HARDWARE`)
   - `"then add to docs how it was done"` (`hazy-monitoring`)
5. **Queued work amendment (`AmendQueued`):**
   - `"maybe add also into the search parameters to look for this"` (`scout`)
   - `"make sure to mark the old proj as legacy"` (`hazy-trade`)
6. **Explicit scoped cancel (`CancelWork`):**
   - `"ok stop doing grok review for the remiander"` (`hazy-trade`)
   - `"nevermind there is a dedicated website section"` (`call-scribe`)

---

## Scenarios

### S5.1 — High-Level Coordination: Steer Active vs Amend Queued vs Queue New Work
- **Given:** `hazy-trade` stack currently has:
  - `ACTIVE wi-1`: `"Build exchange simulator"`
  - `QUEUED wi-2`: `"Add chart UI controls"`
- **Inputs (routed sequentially to `hazy-trade` lane):**
  1. `"wait this should not be an aster simulator. this is for any venue we cnnect"` → Coordinator compares against active `wi-1` and decides **`SteerActive(wi-1)`** (NOT a duplicate queued job!).
  2. `"i do actually wanna see the entries on screen though away from modal the modeal is for config"` → Coordinator compares against queued `wi-2` (chart UI controls) and decides **`AmendQueued(wi-2)`**!
  3. `"I also want to see the candle history above and the ability to have multiple windows with the different timeframes for the individual live candles."` → Distinct feature → Coordinator decides **`QueueWork(wi-3)`**!
- **Assertions:** Active job is steered in place, queued job is refined before execution, and distinct work queues cleanly behind it.

### S5.2 — Fluff Bin Drops Filler Without Polluting Stacks or Sessions
- **Inputs:** `"Ok"`, `"Thabks"`, `"Oops keep goin"`, `"Uh it it's fine then"`.
- **Expected:**
  - Coordinator returns `CoordinatorDecision::DropFluff { reason }` → emits `FluffDropped` event to the bin.
  - **Zero** work items queued, **zero** active jobs interrupted, **zero** noise messages written into any project's harness `SessionStore`.

### S5.3 — `"only design though"` Steers Active Scope Without Cancelling
- **Given:** `hazy-trade-next` has active `wi-1` (`"Design and build draggable price markers modal"`).
- **Input:** `"only design though"`
- **Expected:** Coordinator selects **`SteerActive(wi-1, directive = "Limit scope to design only; do not implement code changes yet.")`**, preserving `wi-1` rather than cancelling it.

### S5.4 — Fast Read-Only Status / Project Query Never Waits Behind Active Worker
- **Given:** `hazy-trade` has a long-running active `wi-1` occupying the worker lane.
- **Input:** `"is the legacy codebase renamed and hazy-trade-next moved to \"hazy-trade\" yet ?"`
- **Expected:**
  - `hazy-trade` lane coordinator inspects project summary + `.md` KB + Git log snapshot and returns **`AnswerDirectly`** immediately (<1s / without waiting for `wi-1` to complete).

### S5.5 — Strict Cross-Project Isolation
- **Given:**
  - `hazy-trade/kb/notes.md` contains `TRADE_ONLY_SECRET_CONTEXT`.
  - `scout/kb/notes.md` contains `SCOUT_ONLY_SECRET_CONTEXT`.
- **Input:** Simultaneous clauses routed to `hazy-trade` and `scout`.
- **Expected:**
  - `ProjectLaneContext` passed to `hazy-trade`'s coordinator contains ONLY `hazy-trade`'s stack, summary, KB, Git log, and session metadata — zero tokens from `scout`.
  - Vice versa for `scout`.

### S5.6 — Decoupled `general` (`Q`) Lane Runs Non-Blocking in Parallel
- **Given:** Both `hazy-trade` and `hazy-chat` have active mutating workers running.
- **Input:** `"So to actually make sure that my code is verifiable, I need to port it to lean identically? Does Lean do concurrency and multithreading and stuff like that?"`
- **Expected:** `general` coordinator answers directly via `AnswerDirectly` immediately while both project workers continue uninterrupted.
