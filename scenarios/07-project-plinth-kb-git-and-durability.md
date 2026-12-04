# 07 — Project Storage Plinth (DB Adapter, Local `.md` KB, Git Log & Durability)

**Abstraction:** Swappable `Store` DB adapter (SQLite initial implementation), `KnowledgeBase` adapter (local `.md` files), `GitLogReader` adapter (`LocalGitLogReader`), and dynamic project lifecycle.
**Goal:** Keep every project's state local-first, inspectable on disk, crash-safe across restarts, and cleanly decoupled behind adapter traits.

---

## Real Evidence From Your Messages

1. **Dynamic new project creation directly from chat (`cli`, `Codex Desktop`):**
   - `"create a new project in HAZYFORGE call it hazy-harness and it will be a rust based harness."`
   - `"please create a new project called hazy-chat in rust scaffold. it will be the backend to an instant messaging application that is super secure"`
   - `"I need a new project under hazyforge just called marketing"`
   - `"to better test, I want to setup basically a new project which is an agent and harness dedicated to actually talking to accomplish a subject."`
2. **Updating durable Markdown KB directly from workflow turns (`wishlist`, `marketing`, `hazyforge-academy`, `anvil-primaris`, `login-app`):**
   - `"tanstack start, zitadel better auth, rust api. maybe update the kb to this new paradigm I expect"`
   - `"I guess update also the knowledge base within this project, the marketing project, to understand and the skills here to do that in the future for media."`
   - `"By the way, if we are using main, for sure change to master and update the knowledge base to know this, that we always use master."`
   - `"in hazy trade update the other agent yamls to match my preference, and add that as docs here and knowledge base"`
   - `"pleas update the knowledge base based on how to do all this and the local docs as well since this is infra work"`
   - `"absolutely no emdashes and replicate my way of talking, but with a professinal tiwat, you can log how i talk in the kb for future reference"`
3. **Preference for plain local Markdown files without external app lock-in (`iOS remote`):**
   - `"I want obsidian essentially not to be used I want the Obsidian not to be used anymore, so do you think you can move it and remove all the mentions from the agent's file?"`

---

## Scenarios

### S7.1 — Dynamic Project Spin-Up Initializes Both DB Row and Local `.md` KB
- **Input:** `"create a new project in HAZYFORGE call it hazy-harness and it will be a rust based harness."`
- **Expected:**
  - Categorizer tags `NewProject("hazy-harness")`, turntable routes to `RouteLane::NewProject`.
  - `Store::upsert_project` persists `id = "hazy-harness"`, `name = "hazy-harness"`, summary `"Rust-based harness"`.
  - `MarkdownKb::ensure_project_kb` creates `<data_dir>/projects/hazy-harness/kb/overview.md` on disk immediately.
  - Project immediately enters the active project roster for subsequent bursts.

### S7.2 — Durable Project KB Updates (Human-Editable `.md` Files)
- **Input:** `"By the way, if we are using main, for sure change to master and update the knowledge base to know this, that we always use master."`
- **Expected:**
  - Project agent calls `kb_write(slug = "conventions", title = "Git Conventions", content = "Always use `master` as the default branch, not `main`.")`.
  - File appears cleanly on disk at `<data_dir>/projects/<id>/kb/conventions.md` as plain readable Markdown.
  - If the user manually edits `conventions.md` in any text editor, the very next `kb_read` / `summarize_kb` call sees the user's edit immediately (no stale cache mismatch!).
  - Path traversal slugs (`../escape`, `/etc/passwd`) are rejected with `InvalidInput`.

### S7.3 — Local Git Log Plinth Snapshot
- **Given:** A project linked to a local `repo_path` on disk.
- **Expected:**
  - `LocalGitLogReader::read_repo_snapshot` returns current branch (`master` / `main`), dirty flag, and last `N` commits (`hash`, `short_hash`, `subject`, `author`, `timestamp`).
  - If `repo_path` is unset or not yet `git init`'d, returns an empty `GitRepoSnapshot` gracefully without failing the turn.

### S7.4 — Cold Restart Durability & Automatic Queue Recovery
- **Given:**
  - Process #1 writes:
    - Raw messages into SQLite `history_messages`
    - 2 projects (`hazy-trade`, `scout`) with summaries and `.md` KB docs
    - `wi-1` (`Queued`) on `hazy-trade`
    - 1 `Pending` `?` `ClarificationPrompt`
    - Prior `Harness` conversation turns in `harness_sessions` (`hazy-trade:default`)
  - Process #1 exits abruptly (drops store & orchestrator).
- **Action:** Process #2 opens the same `<data_dir>` (`anvil.db` + `projects/*/kb/*.md`) and runs `resume_pending_work()`.
- **Expected:**
  - `recent_history` returns all prior messages in exact chronological order.
  - All local `.md` KB docs remain readable.
  - Pending `?` clarification is still listed by `/pending` and answerable after restart.
  - `hazy-trade`'s `wi-1` automatically resumes, loads prior `hazy-trade:default` session history from SQLite, and finishes to `Completed`.

### S7.5 — Swappable DB Adapter Contract
- **Requirement:** Zero SQLite types (`rusqlite`) leak into `anvil-core`. Any storage backend implementing the `Store` trait (SQLite first, later Postgres / LibSQL / Turso / in-memory) passes the exact same conformance test suite covering:
  - `history_messages` monotonic tail ordering
  - `projects` `last_active_at DESC` ordering (most-recently-touched first!)
  - Atomic per-project `next_work_item_id` (`wi-1`, `wi-2`, ...)
  - `work_items` active/queued priority ordering (`Active` top, then `Queued` by `priority DESC, created_at ASC`)
  - `clarifications` lifecycle (`Pending` → `Resolved` / `Dismissed`)
  - `harness_sessions` bridged cleanly to `harness_core::SessionStore`
