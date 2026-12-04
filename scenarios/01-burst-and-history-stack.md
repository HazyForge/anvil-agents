# 01 — Burst Window & Raw History Stack

**Abstraction:** Ingress `BurstBuffer` (timer + orange crate) and durable `HistoryStore` (`history stack`).
**Goal:** Coalesce rapid back-to-back messages into a single burst before spending an LLM call, while guaranteeing zero loss of raw messages.

---

## Real Evidence From Your Messages

Observed **427 rapid burst pairs** (`<= 45s` apart) in your local ChatGPT/Codex transcripts. Real verbatim pairs:

1. **Design request + immediate architecture pivot (`0.0s`, `hazy-chat`):**
   - `m1`: `"redesign the hazy chat to basically look like discord with the server room, with the canon style for hazy forge"`
   - `m2`: `"Maybe we use not flutter for the windows app ? or something like rust gpu"`
2. **Immediate scope revision (`0.0s`, `hazy-trade-mobile`):**
   - `m1`: `"could you actually make it into a script for this repo to run ?"`
   - `m2`: `"I guess more like a skill"`
3. **Clarification + follow-up docs task (`0.0s`, `hazy-monitoring`):**
   - `m1`: `"I dont mean about the alerts from prometheuse I mean custom when My sites are down"`
   - `m2`: `"then add to docs how it was done"`
4. **Immediate self-cancellation (`0.0s`, `hazy-trade`):**
   - `m1`: `"I at least hope they're temporary"`
   - `m2`: `"Uh it it's fine then"`
5. **Constraint + workspace reminder (`0.0s`, `Codex`):**
   - `m1`: `"i do not want to do anything firebase"`
   - `m2`: `"i thought we were using that self hosted version, make sure you are looking at the wsl project"`
6. **Typo fix right after send (`0.0s`, `socialmedia-poster`, iOS remote):**
   - `m1`: `"I may clean up my Linux storage so you have storage to work."`
   - `m2`: `"I meant *"`

---

## Scenarios

### S1.1 — Coalesce Rapid Refinement Burst Into One Crate
- **Given:** `quiet_window = 500ms`, `max_window = 2500ms`.
- **Input:**
  - `t = 0ms`: `"redesign the hazy chat to basically look like discord with the server room, with the canon style for hazy forge"`
  - `t = 200ms`: `"Maybe we use not flutter for the windows app ? or something like rust gpu"`
- **Expected:**
  - Both raw messages persist to `history stack` immediately upon arrival (at `t = 0ms` and `t = 200ms`) with monotonic order and unique IDs.
  - Quiet timer resets on `m2` and flushes **1** `MessageBurst` at `t ≈ 700ms` containing `[m1, m2]` and both `source_message_ids`.
  - Downstream categorizer is called **once**, not twice.

### S1.2 — Self-Correction Inside One Burst (`script` → `skill`)
- **Given:** Active burst window (`500ms`).
- **Input:**
  - `t = 0ms`: `"could you actually make it into a script for this repo to run ?"`
  - `t = 250ms`: `"I guess more like a skill"`
- **Expected:**
  - Both `m1` and `m2` remain verbatim in `history stack` (audit trail never mutated).
  - Flushed burst preserves ordered message list `[m1, m2]` so the categorizer sees `m2` supersedes `"script"` with `"skill"` rather than queueing two conflicting jobs.

### S1.3 — Max Window Cap Under Continuous Typing
- **Given:** `quiet_window = 500ms`, `max_window = 1500ms`.
- **Input:** User sends 6 short messages every `300ms` (`t = 0, 300, 600, 900, 1200, 1500ms`).
- **Expected:**
  - Burst does **not** starve forever; it flushes at `max_window` (`t ≈ 1500ms`) with messages `1..5` (or `max_messages` cap), and subsequent messages start a fresh burst crate.

### S1.4 — Manual / Explicit Flush & Crash Safety
- **Given:** User sends `m1` and immediately runs `/flush` (or process exits before `quiet_window` fires).
- **Expected:**
  - `m1` is already durable in `history stack` even if the process dies before flush.
  - `/flush` emits the pending burst immediately and resets timers cleanly.

### S1.5 — Self-Resolved Chatter Inside Burst
- **Input:**
  - `t = 0ms`: `"I at least hope they're temporary"`
  - `t = 180ms`: `"Uh it it's fine then"`
- **Expected:**
  - Stored verbatim in `history stack`, coalesced into one burst, and handed downstream so the categorizer/coordinator can classify the net burst as non-actionable (`fluff`) instead of acting prematurely on `m1`.
