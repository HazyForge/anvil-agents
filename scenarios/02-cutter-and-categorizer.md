# 02 — Context-Aware Cutter & Categorizer

**Abstraction:** Pluggable `Categorizer` adapter (orange cutter + grey categorizer + LLM/classifier socket reading `history stack` tail + active project stacks & summaries).
**Goal:** Cut messy, voice-dictated, multi-topic bursts into clean `clauses + metadata` trays (`A`, `B`, `Q`, `NewProject`, `?`) without falling for naive keyword traps.

---

## Real Evidence From Your Messages

1. **Multi-clause mixed intent in one message (`scout`):**
   - `"How can I mark leadss ? I still dont see ? can you fix what’s blocking the Facebook runner and trigger a run for the leads we marked? I want to see it actually follow through and comment."`
   - Contains: (a) UI/usage **question**, (b) **bug fix** work item, (c) **trigger run** follow-up — all for `scout`, with typo `leadss`.
2. **Style-reference trap mentioning two projects (3 separate real instances!):**
   - `"in the same style of hazy chat I need a hazy trade icon"` → Target is **`hazy-trade` ONLY** (`hazy-chat` is only a visual reference!).
   - `"followying the style of hazy chats logo I need a slogo for hazyforge scout"` → Target is **`scout` ONLY** (with typos `followying`, `slogo`).
   - `"need an icon for this app in the style of hazy chat give me a sheet"` → Target is active thread's project (`anvil-primaris`), NOT `hazy-chat`.
3. **Voice-dictated run-on without punctuation (`hazy-sites`, `hazy-trade`):**
   - `"i need to make sure to have rybbit set up on all of the hazyforge site the studio learn beacon and media nd the home one so I can start looking at who is visiting what and what they are doing on the site I want the recording set up for everyone"`
   - `"price markers, I want you to put a floating draggable hideable modal because they are big deal and sticky to the viewport when dragging but in viewport area and also the ability embed into the view aswell as a window for things like mobile."`
4. **Cross-project check spanning two tracked systems (`i-have-a-lot-of-docker`):**
   - `"I thought that I had moved the cal system to my cluster on anvil primaris can you check ?"`
5. **Ack fluff + real work in one sentence (`hazy-trade`):**
   - `"Ok I like that, set it up also that it can create template pipelines and in our case we want a percent exit and protection"`
6. **Decoupled conceptual question (`Q` lane, `hazy-trade-next`):**
   - `"So to actually make sure that my code is verifiable, I need to port it to lean identically? Does Lean do concurrency and multithreading and stuff like that?"`
7. **Dynamic new project creation (`cli`):**
   - `"create a new project in HAZYFORGE call it hazy-harness and it will be a rust based harness."`
   - `"I need a new project under hazyforge just called marketing"`

---

## Scenarios

### S2.1 — Split Packed Multi-Intent Message Without Losing Context
- **Context:** Tracked projects include `scout` (active lead scraper & Facebook runner) and `hazy-trade`.
- **Input:** `"How can I mark leadss ? I still dont see ? can you fix what’s blocking the Facebook runner and trigger a run for the leads we marked? I want to see it actually follow through and comment."`
- **Expected `clauses + metadata`:**
  1. `subject = Project("scout")`, `intent = Question`, `confidence = Clear`, `text = "How can I mark leads in Scout?"`
  2. `subject = Project("scout")`, `intent = NewWork`, `confidence = Clear`, `text = "Fix what is blocking the Facebook runner and trigger a run for the marked leads so it follows through and comments."`
- **Assertions:** Typos (`leadss`) do not prevent matching `scout`; both clauses carry the originating `burst_id` and `source_message_ids`.

### S2.2 — Multi-Project Style-Reference Trap (Do Not Misroute or Mark Ambiguous)
- **Context:** Active projects: `hazy-chat`, `hazy-trade`, `scout`.
- **Input:**
  - Case A: `"in the same style of hazy chat I need a hazy trade icon"`
  - Case B: `"followying the style of hazy chats logo I need a slogo for hazyforge scout"`
- **Expected:**
  - Case A emits **1** clause: `subject = Project("hazy-trade")`, `intent = NewWork`, `confidence = Clear`. **`hazy-chat` is NOT routed work.**
  - Case B emits **1** clause: `subject = Project("scout")`, `intent = NewWork`, `confidence = Clear`. **`hazy-chat` is NOT routed work.**
- **Why this matters:** Proves why naive keyword/substring matching fails and why the categorizer must understand subject vs reference modifier.

### S2.3 — Separate Decoupled General Question (`Q`) From Active Coding Project
- **Context:** `hazy-trade` is the most recently active project (`wi-1` active).
- **Input:** `"So to actually make sure that my code is verifiable, I need to port it to lean identically? Does Lean do concurrency and multithreading and stuff like that?"`
- **Expected:**
  - `subject = General` (`Q`), `intent = Question`, `confidence = Clear`.
  - Does **not** queue mutating work onto `hazy-trade` and does **not** wait behind `hazy-trade`'s active worker.

### S2.4 — Voice-Dictated Run-On Kept Cohesive (Do Not Over-Split)
- **Context:** Active project `hazy-sites` (summary mentions Studio, Learn, Beacon, Media, Home sites).
- **Input:** `"i need to make sure to have rybbit set up on all of the hazyforge site the studio learn beacon and media nd the home one so I can start looking at who is visiting what and what they are doing on the site I want the recording set up for everyone"`
- **Expected:**
  - Emits **1** cohesive `NewWork` clause for `hazy-sites` (NOT 5 fragmented clauses for each subdomain), preserving the recording requirement.

### S2.5 — Conservative Ambiguity Tagging (`Confidence::Unsure`)
- **Context:** Both `hazy-trade` (`wi-1: Fix Aster position loop`) and `scout` (`wi-1: Facebook runner`) have active work items.
- **Input:** `"just stop it and then tell me how to do this in the future"`
- **Expected:**
  - Because `"it"` could plausibly target either active job, categorizer marks `confidence = Unsure` (and `subject = Unsure`) so the deterministic router sends it onto the `?` orange belt instead of guessing destructively.

### S2.6 — Context-Aware Superseding Inside a Coalesced Burst
- **Context:** Active project `hazy-trade-mobile`.
- **Input Burst:**
  - `m1`: `"could you actually make it into a script for this repo to run ?"`
  - `m2`: `"I guess more like a skill"`
- **Expected:**
  - Emits **1** net clause (`NewWork`, `"make it into a skill for this repo"`), not two competing clauses.

### S2.7 — Pluggable Classifier Adapter Contract
- **Requirement:** `Categorizer` is a trait accepting `(&MessageBurst, &CategorizerContext) -> Result<Vec<TaggedClause>>`, with strict typed schema output (e.g. `schemars` + `JsonSchemaHook` on bare `harness`, or TypeSafe Jev typed-choice adapter, or scripted mock adapter in tests).
