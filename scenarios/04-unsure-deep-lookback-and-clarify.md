# 04 — Unsure (`?`) Deep Lookback & User Confirmation Card

**Abstraction:** `UnsureResolver` + `ClarificationStore` (orange `?` belt → magnifying lens over deeper `history stack` + purple per-project KB stack → green LLM gem → either **auto-resolve return belt** OR **phone / ask-user confirmation card**).
**Goal:** Resolve vague references cheaply from deeper context when unambiguous, and only interrupt the user with a crisp confirmation card (`[Yes]` / `[No, something else]`) when genuine ambiguity remains.

---

## Real Evidence From Your Messages

Observed **224 short, pronoun-heavy, or context-dependent utterances** in your transcripts:

1. **Vague follow-ups resolvable via deeper history + KB (no user nag needed):**
   - `"deployed too ?"` (`calendar` — right after talking about TestFlight build)
   - `"is this live data ?"` (`hazy-trade` — during chart work)
   - `"where the runner code ?"` (`scout` — only `scout` has a runner KB doc)
   - `"but make it look left"` (`hazy-trade` — immediately following bull/bear icon generation)
   - `"i needf bear equivlnt"` (`hazy-trade` — follow-up to bull icon)
   - `"turn it on so I can test"` (`hazy-trade-next`)
   - `"ok why only 6 ? there should be many more I feel like"` (`hazy-trade`)
   - `"wait that bash hangs when I run"` (`hazy-trade`)
   - `"Run fresh start"` (`hazy-trade-next`, iOS remote — refers to the documented `fresh-start` playbook!)
2. **Genuine multi-project / destructive ambiguity (MUST ask user):**
   - `"just stop it and then tell me how to do this in the future"`
   - `"no dont use that skill"`
   - `"cancel that"` / `"stop that"`
3. **Real user replies to confirmation prompts & choices:**
   - Numbered pick: `"use 1"` (`anvil-primaris`)
   - Correction / "No, something else": `"i meant the save tab groups"` (`HARDWARE`)
   - Scoped negation + redirect: `"No, not off the shelf greenhouse, but the racks, yes."` (`HARDWARE`)
   - Negation with explicit preference: `"no dont port it worked in browser I would rather keep webpu"` (`hazy-trade`)

---

## Scenarios

### S4.1 — Auto-Resolve From Per-Project Markdown KB (Zero User Interruption)
- **Given:**
  - `scout/kb/runner.md` documents the Facebook/Reddit scraper runner (`scout-runner-core`).
  - `hazy-trade/kb/overview.md` documents trading pipelines and candles (no mention of runner).
  - Deeper history has unrelated recent turns about `calendar`.
- **Input:** `"where the runner code ?"` (routed to `?` by fast categorizer because no project name was mentioned).
- **Expected:**
  - `UnsureResolver` inspects deeper history + per-project KB summaries, matches `scout/kb/runner.md`, and returns `ResolveOutcome::Resolved([TaggedClause { subject: Project("scout"), intent: Question, confidence: Clear }])`.
  - Clause re-enters the deterministic turntable → routes to `scout` lane → answered directly.
  - **Zero** `ClarificationPrompt`s are created.

### S4.2 — Auto-Resolve Short Follow-Up From Deeper History Stack
- **Given:** Earlier turns in `history stack` discussed TestFlight deployment for `calendar` (`"Ok should be on testflight"`).
- **Input:** `"deployed too ?"` → initially tagged `Unsure`.
- **Expected:**
  - Deep lookback reads `recent_history(30)`, ties `"deployed too ?"` to `calendar`, returns `ResolveOutcome::Resolved` → routes back to `calendar` lane for a fast status check.

### S4.3 — Ask User Confirmation Card (`[Yes]` Path)
- **Given:**
  - `hazy-trade` has active `wi-1` (`"Fix Aster simulator loop"`).
  - `scout` has active `wi-1` (`"Run Facebook lead scraper"`).
- **Input:** `"just stop it and then tell me how to do this in the future"`
- **Expected:**
  - Fast categorizer flags `Unsure` → `?` resolver sees TWO active jobs and refuses to guess destructively.
  - Persists a `Pending` `ClarificationPrompt` and emits `ClarificationNeeded`:
    - Question: `"Cancel wi-1 in Hazy Trade?"`
    - Option 1 (`id = "yes"`): `"Yes"` (carries concrete `resolved_clause` for `hazy-trade`, `wi-1`, `Cancel`)
    - Option 2 (`id = "other"`, `is_custom_fallback = true`): `"No, something else"`
  - User answers `"1"` or `"use 1"` or `"Yes"`.
  - Clarification transitions `Pending → Resolved`, user's reply is recorded on `history stack`, and the `resolved_clause` re-enters the turntable → cancels `hazy-trade`'s `wi-1` while `scout`'s `wi-1` keeps running untouched.

### S4.4 — Ask User Confirmation Card (`[No, something else]` Freeform Correction Path)
- **Given:** Same pending confirmation card `"Cancel wi-1 in Hazy Trade?"`.
- **Input (user reply):** `"No, I meant the Facebook runner in Scout"` (analogous to your real `"i meant the save tab groups"`).
- **Expected:**
  - Old clarification marks `Resolved` with `user_freeform` saved; reply appends to `history stack`.
  - **Critical invariant (regression test):** Re-categorization feeds ONLY the clean user correction (NOT a multi-line wrapper like `"Original request: ...\nUser answer: ..."`) alongside `history_tail`, so it produces 1 clean `Project("scout") / Cancel` clause without looping back into a duplicate clarification!
  - `scout`'s `wi-1` is cancelled; `hazy-trade`'s `wi-1` keeps running.

### S4.5 — Bounded Recursion Guard (Never Infinite-Loop on `?`)
- **Given:** A clause resolves back to `Unsure` twice in a row.
- **Expected:** At max depth (`depth >= 2`), orchestrator stops re-resolving and deterministically emits a fallback `ClarificationPrompt` so the pipeline can never spin infinitely.
