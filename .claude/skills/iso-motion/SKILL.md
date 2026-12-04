---
name: iso-motion
description: Builds, edits, checks and renders animated explainer, showcase and demo cuts over the anvil-iso canvas with the iso-motion library (apps/excalidraw-bridge/src/iso-motion), covering beats, camera, spotlight, flow arrows, stage rail, code callouts with leaders, subtitles, chapter cards between parts and title cards. Use when asked to make, re-edit, re-time or re-render an Iso Studio video or animation, to add a storyboard cut, or to add or change a reusable animation component. Covers the technique only; the subject of each video comes from the user and the recording.
---

# iso-motion animation edits

An edit is **plain data** (`MotionSpec`) played over a **recorded event stream** in Iso Studio. Every frame is a pure function of script time, so any moment can be seeked, checked as a still, and recorded frame-accurately.

| Piece | Path (from `apps/excalidraw-bridge/`) |
|---|---|
| Library (React only, no app imports) | `src/iso-motion/` (see its `README.md`) |
| Studio adapter + DOM targets | `src/showcase/studioHost.ts`, `src/showcase/studioTargets.ts` |
| Cuts | `src/showcase/storyboards/*.ts`, registered in `storyboards/index.ts` |
| Recordings | `public/recordings/*.json` |
| Event / chat lister | `scripts/recording-events.mjs` |
| Spec dump (diff refactors) | `scripts/dump-storyboards.mjs` |
| Stills, probes, mp4 | `scripts/record-showcase.mjs` |
| Render from a frozen build | `scripts/render-frozen.sh` |
| Starter cut | `templates/storyboard.ts` (this skill) |

The recorder drives headless Chromium under Playwright's virtual clock. That's what makes frames exact, so use it for stills and renders even though BrowserOS neo is the default for ordinary browsing.

## Workflow

Run everything from `apps/excalidraw-bridge/`. The dev server is `npm run dev` on `127.0.0.1:5177`. Check it with `curl -s -o /dev/null -w "%{http_code}" http://127.0.0.1:5177/` before starting another.

### 1. Read the recording

```bash
node scripts/recording-events.mjs public/recordings/<rec>.json --types
```

```bash
node scripts/recording-events.mjs public/recordings/<rec>.json --chat
```

```bash
node scripts/recording-events.mjs public/recordings/<rec>.json --type <a,b> --grep <text> --from <i> --to <j>
```

- Write the indices the edit depends on as a comment block at the top of the storyboard.
- **Cursor rule:** seeking applies `events[0..cursor)`. To show event `#i`, key the cursor to `i + 1`.
- `--chat` gives the bubble ids (`m<seq>` for user messages, `a<seq>` for replies) that `bubble(id)` / `bubbleSelector(id)` target.

### 2. Find targets

```bash
node scripts/record-showcase.mjs --url http://127.0.0.1:5177 --cut <cut> --stills <dir> --at <t> --nodes
```

- `--nodes` lists every scene node id with its viewport rect at that moment, with `*` marking the ones on screen. Nodes only exist once their events have played.
- Aim inside a node with `nodeAt(id, fx, fy)`. Fractions are of the node's footprint, so probe and adjust them until a leader or arrow lands on the right block.
- DOM targets live in `studioTargets.ts`. When a new element needs targeting, add a stable `data-*` attribute in the app and a helper there. Never rely on structural selectors like `:last-child`, which break as soon as the UI changes.

### 3. Plan beats

One idea per beat, laid out with `sequence([["intro", 3.6], ["partA", 5], …])`. Every part beat follows the same recipe so viewers learn the rhythm:

| dt (beat-relative) | What happens |
|---|---|
| +0.1 | spotlight moves to the new part(s); stage rail marks the stage |
| +0.15 → +0.45 | flow arrows draw what moves (stagger them ~0.3s) |
| +0.15 | first subtitle |
| +1.0 | camera arrives (move 1.0–1.4s); code card appears |
| about half-way | second subtitle: the consequence, often with a chat-side flow |
| end − 0.1 | flows and card end (defaults) |

Durations:
- Intro: 3–4s.
- A part with a card: 4.6–5.6s.
- Chapter card: 2.4–2.6s.
- End card: at least 4s, so the full line holds for a second.

**Chapter beats** ("Step 3 of 7" interstitials) go in front of each new part of a pipeline, not in front of revisits:
- Give the beat a `chapter` (`steps`, `focus`, one short `sub` line of about 7 words); keep `steps` in one const shared with the title card.
- In the part beat that follows, land the camera at `-0.45` and switch the first spotlight and rail keys at `-0.9`, so the part is framed and lit when the card lifts.
- Only move the camera under the card if its target node exists at that cursor (`--nodes` at the chapter's time). A node the part beat creates keeps its camera inside the beat.
- Event keys must hold through the chapter: the part beat's first key repeats the previous cursor.
- If chapters carry the step numbers, drop numbers from the code cards' kickers so they never disagree.

Subtitles:
- Keep them under about 3.5 words per second (duration ≥ words / 3.5 + 0.5s).
- Split anything over about 14 words into two captions within the beat.

Event-cursor jumps:
- Place them while the camera is settling.
- Jumps over 100 events ease automatically (good for scrubs); smaller jumps play linearly.

### 4. Author

1. Copy `templates/storyboard.ts` to `src/showcase/storyboards/<name>.ts`.
2. Register it in `storyboards/index.ts`. The spec `id` must equal the key.
3. Write each beat as a `BeatPlan` with beat-relative times, and let `composeBeats(plans, { cardLayout })` flatten them.
4. Keep spec-level tracks (`spotlight` start/end/dim, `stageRail` steps, `titleCard`) outside the plans.
5. Use `nodeAt`, `domAt`, `spotNode`, `spotDom`, `linked` and `codeSection` instead of hand-writing objects.
6. Preview at `http://127.0.0.1:5177/?showcase&cut=<name>`.

### 5. Verify the data

- `npx tsc --noEmit`.
- For refactors or re-timing that should not change output, diff the spec:

```bash
node scripts/dump-storyboards.mjs --cut <name> > before.json
```

Then make the edit, dump to `after.json`, and compare numerically with a 1e-9 tolerance.

### 6. Stills loop

Take stills at the moments that matter, using `--scale 1` and the session scratchpad as `<dir>`:
- each beat start + ~1.6s (card and flows visible);
- each chapter mid-hold (start + ~1.1s), mid-wipe-out (end − 0.22s) and the reveal (end + 0.1s);
- the second subtitle;
- every chat-side flow;
- the title card.

Then look at every still. Check:
- each leader and flow endpoint lands on the part it names, and both ends are on screen;
- no label overlaps another label, the card, or the subtitle;
- the subject sits to the right of the card and above the subtitle;
- the captions are true for what the canvas and chat show at that moment;
- the stage rail highlights the part being shown.

Fix, then re-capture only the times you touched. Finally, take one still of every other cut (e.g. `promo`) to make sure shared library changes didn't break it.

| Symptom | Fix |
|---|---|
| Subject or flow source hidden under the code card | raise camera `fx` (0.63–0.72) or lower `zoom` |
| Subject under the subtitle | lower camera `fy` (0.36–0.5) |
| Flow starts or ends off screen | lower `zoom` / move `fy`, or pick a visible point on the same part |
| Flow label sits on a part label | flip the `bend` sign or shift an endpoint's `fx`/`fy` |
| Leader crosses the card or doubles back | aim at the part's near side, or set `labelSide` toward open space |
| Leader to a chat bubble hits the wrong row | target `bubble(id)` / a `data-*` attribute, not position |
| Card looks empty in a still | its lines reveal one by one; take the still ≥ 1s after the card starts |
| Chapter reveal shows the old framing, then the camera moves | land the part's camera at `-0.45` (only if its node exists by then) |

### 7. Render, only when the user asks

```bash
scripts/render-frozen.sh --cut <name> --poster ../../assets/showcase/<name>-poster.png
```

- This builds into a temp dir, serves it on port 5187, records 1080p30 to `../../assets/showcase/<cut>.mp4` (`--out` to change), then cleans up.
- Rendering from the frozen build means edits from you, the user or another agent can't hot-reload the page mid-capture.
- `--speed 0.9` gives a slower variant.
- Run it in the background. It renders frame by frame and takes several times the video's length.
- Send the mp4 with SendUserFile when it's done.

## Cuts are raw footage

Rendered cuts get chopped and finished in an editor (e.g. After Effects), so make them easy to cut:
- Keep each beat self-contained: its spotlight, flows, card and captions start and end inside the beat.
- Give each beat a clean start and end with nothing mid-motion across the boundary, so any beat can be lifted out on its own.
- Chapter beats are separate beats, so each can be kept or dropped in the edit. Cutting one leaves a jump cut to a part that is already framed.
- Leave music, voice-over, branding and outside context to the edit.

## Accuracy

- Every caption, flow label and card must match what the recording shows at that moment. Check with the event lister, and never claim causality, parallelism or completion the events don't show.
- Quote code from the real files, trimmed with `…`. Plain-English comments are fine.
- A cut shows only this application: its parts, its chat and its event log. Comparisons with other products, marketing claims and outside references never go in a cut. They are added later in post-production.

## Extending the library

New visual behavior goes through the same five steps:
1. Add the data type to `types.ts` and `MotionSpec`.
2. Compute it per frame in `director.ts` (it must be a pure function of `t` and resolvable targets).
3. Add a component to `components.tsx` and wire it into `IsoMotionOverlay` at the right layer.
4. Add `im-` styles to `iso-motion.css`.
5. Export it from `index.ts` and document it in `README.md`.

App-specific behavior (modals, scrolling, app state) belongs in the host (`studioHost.ts`), never in `src/iso-motion/`. Re-run the spec diff and stills for every existing cut after a library change.
