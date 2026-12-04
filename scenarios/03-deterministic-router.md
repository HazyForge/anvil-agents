# 03 — Deterministic Turntable Router

**Abstraction:** Plain-code `route_clause(&TaggedClause, &[Project]) -> RouteLane` (black circular turntable on the center platform).
**Goal:** Perform zero-latency, zero-LLM, 100% deterministic switching of every `TaggedClause` tray onto its exact lane belt.

---

## Real Evidence From Your Messages

Your workspace routinely juggles aliases, short names, and typos across a dozen projects:
- `"hazy-trade"` / `"hazy trade"` / `"hazy-trade-next"`
- `"hazy-chat"` / `"hazy chat"` / `"hazy chats"`
- `"anvil-primaris"` / `"anvil primaris"` / `"anvil-pprimaris"`
- `"calendar"` / `"cal"` / `"cal system"`
- `"scout"` / `"hazyforge scout"`
- `"hazy-harness"` (spun up dynamically from `"create a new project in HAZYFORGE call it hazy-harness"`)

The turntable router must be completely predictable and **never** silently drop a clause or invent a bogus lane when the categorizer hallucinates an unknown project ID.

---

## Scenarios

### S3.1 — 4-Way Deterministic Switching
- **Given:** Known projects:
  - `hazy-trade` (`name = "Hazy Trade"`, `aliases = ["trade", "ht"]`)
  - `scout` (`name = "HazyForge Scout"`, `aliases = ["hazyforge scout"]`)
- **Input Clauses:**
  1. `subject = Project("hazy-trade")`, `confidence = Clear` → `RouteLane::Project("hazy-trade")`
  2. `subject = Project("hazyforge scout")`, `confidence = Clear` → `RouteLane::Project("scout")` (canonicalized via alias!)
  3. `subject = General`, `confidence = Clear` → `RouteLane::General`
  4. `subject = NewProject("hazy-harness")`, `confidence = Clear` → `RouteLane::NewProject("hazy-harness")`
  5. `subject = Unsure`, `confidence = Clear` → `RouteLane::Unsure`
- **Assertions:** Zero LLM calls; deterministic canonical `project_id` resolution.

### S3.2 — Confidence Gate Overrides Subject
- **Input:** `subject = Project("hazy-trade")`, `intent = Cancel`, `confidence = Unsure`.
- **Expected:** Routes to **`RouteLane::Unsure`**, NOT `RouteLane::Project("hazy-trade")`.
- **Why:** Destructive or uncertain classifications must always traverse the `?` deep-lookback / confirmation path even if the categorizer had a tentative project guess.

### S3.3 — Hallucinated or Unknown Project Fails Safe to `?`
- **Input:** `subject = Project("nonexistent-proj")`, `confidence = Clear`.
- **Expected:** Routes to **`RouteLane::Unsure`** (never panics, never silently drops, never auto-creates an unintended project).

### S3.4 — `NewProject` Matching an Already-Tracked Project Reuses Existing Lane
- **Given:** `hazy-chat` already exists in the project roster.
- **Input:** `subject = NewProject("Hazy Chat")`, `confidence = Clear`.
- **Expected:** Routes cleanly to **`RouteLane::Project("hazy-chat")`** instead of creating a duplicate project slug.

### S3.5 — Empty `NewProject` Name Fails Safe to `?`
- **Input:** `subject = NewProject("   ")`, `confidence = Clear`.
- **Expected:** Routes to **`RouteLane::Unsure`**.
