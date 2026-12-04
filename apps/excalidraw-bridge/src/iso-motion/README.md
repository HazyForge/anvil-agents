# iso-motion

Descriptive animation components for the anvil-iso engine: spotlights, flow arrows, code callouts
with leaders, subtitles, a stage rail, chapter and title cards, and a camera, all layered over a
live iso canvas.

It depends only on React and knows nothing about the app it runs in. The app connects to it through
one adapter (`IsoMotionHost`) and describes each edit as plain data (`MotionSpec`).

```
src/iso-motion/         the library (this folder)
src/showcase/           Iso Studio's adapter + storyboards (app-specific)
  studioHost.ts         createStudioHost(): IsoMotionHost for the studio
  studioTargets.ts      named DOM targets (composer, send button, slider, chat bubbles)
  storyboards/*.ts      one MotionSpec per cut (explainer, promo)
scripts/record-showcase.mjs   frame-accurate mp4 / still recorder (--probe, --nodes)
scripts/render-frozen.sh      record from a frozen build (no hot reload mid-capture)
scripts/recording-events.mjs  list a recording's events and chat ids
scripts/dump-storyboards.mjs  print specs as JSON, to diff edits
```

The step-by-step workflow (planning beats, timing, stills checklist, fixes) is the `iso-motion`
skill at `.claude/skills/iso-motion/SKILL.md` in the repo root.

## How it works

Everything is a **pure function of script time `t`**. `useIsoMotion` evaluates the spec at `t` each
frame: it seeks the recorded event stream, types into the composer, moves the camera, then publishes
a `MotionFrame` that `<IsoMotionOverlay>` renders. Seeking, scrubbing and recording under a virtual
clock all produce identical frames.

```tsx
const store = useIsoMotion({ spec, host, enabled, ready, autoplay, speed });
return <IsoMotionOverlay store={store} />;
```

`window.__isoMotion` exposes `play / pause / seek / time / duration / nodeRect / resolve / nodes` for
the recorder and for debugging (`nodes()` needs the viewport's optional `listNodeIds`).

## The host contract (`IsoMotionHost`)

| Member | Required | Purpose |
|---|---|---|
| `viewport()` | yes | camera + node geometry (`IsoViewportHandle` satisfies it) |
| `canvas()` | yes | element the iso canvas renders into |
| `subtitleFloor()` | | subtitles sit above this element's top edge |
| `eventCount / seek / eventText` | | drive a recorded event stream from `spec.events` |
| `setText(slot, text)` | | typing cues (e.g. a chat composer) |
| `toggle(action, on, args)` | | app actions for `toggles` windows (e.g. open a modal) |
| `onFrame({ t, dt, continuous })` | | app-specific per-frame choreography |

## Spec tracks (`MotionSpec`)

All times are script seconds. Use `sequence()` to lay out beats so re-timing one shifts the rest:

```ts
const { beats: B, end } = sequence([["intro", 3.6], ["history", 5], ["lanes", 5.6]]);
B.history.at(1.0); // absolute time 1s into the history beat
```

| Track | Shows |
|---|---|
| `events` | event-cursor keys; big jumps ease like a hand on a slider |
| `text` | type / paste into a host slot, then "send" with a ripple |
| `camera` | shots on `fit` or a node at a zoom and screen position, with drift |
| `captions` | `headline` cards or centred `subtitle`s, with an optional kicker line |
| `spotlight` | dims everything but the focused nodes / DOM elements; keys crossfade |
| `flows` | pink arrows with travelling packets and a label: what moves from A to B |
| `stageRail` | pipeline pills across the top; keys say which stages are active |
| `callouts` | code cards; a line's `link` draws a leader + plain-English label to its part |
| `pointer` | cursor keys, clicks and press-and-hold drags |
| `links`, `focusRings`, `toggles`, `domFades` | UI-side emphasis (e.g. a docked diff panel) |
| `chapters` | interstitial cards between parts: the pipeline as a chain, finished steps ticked, the next one popped forward |
| `titleCard` | closing card with a name → verb flow line or numbered steps |

## Writing a cut beat by beat

`composeBeats` lets a storyboard keep everything for one beat together (camera, captions,
spotlight, rail, flows, code card, typing, pointer) with times relative to the beat's start, and
flattens it into the tracks above:

```ts
const beats = composeBeats(
  [
    {
      beat: B.history,
      camera: { move: 1.3, target: { kind: "node", node: "ingress", zoom: 1.2, fx: 0.63, fy: 0.56 }, drift: 0.01 },
      captions: [{ at: 0.15, text: "Your message is saved first." }],
      spotlight: [{ at: 0.1, focus: [spotNode("history")] }],
      flows: [{ at: 0.15, from: domAt(".bubble"), to: nodeAt("history"), label: "saved" }],
      card: { id: "history", title: "Save every message", sections: [codeSection({ label: "Code" }, ["…"])] },
    },
  ],
  { cardLayout: { x: 22, y: 64, width: 556 } }
);
const spec: MotionSpec = { id, title, duration, captionStyle: "subtitle", camera: [], ...beats.tracks,
  spotlight: { start, end, keys: beats.spotlightKeys }, stageRail: { start, end, steps, keys: beats.railKeys } };
```

Defaults: camera arrives at +1.0; a caption ends 0.15s before the next one (or the beat end);
flows and cards end 0.1s before the beat ends; cards start at +1.0.

### Chapter cards between parts

A beat whose plan has a `chapter` becomes an interstitial: "Step 3 of 7", the step's name, one plain
line, and the whole pipeline as a chain of chips (finished steps get a tick, the focused one pops
forward and glows). It wipes in from below and, over its last 0.45s, wipes out through the top.

```ts
const PIPELINE = [{ name: "History stack", verb: "saves" }, { name: "Categorizer", verb: "labels" }, …];
{ beat: B.chCategorizer, chapter: { steps: PIPELINE, focus: 1, sub: "An AI labels what you asked for." } }
```

- `focus` takes one index or several (`[0, 1]` → "Steps 1–2 of 7"); `done` defaults to every step
  before the first focused one; `kicker` and `headline` override the defaults.
- `layout: "band"` draws a strip across the middle instead of covering the viewport; `tone: "light"`
  matches the title card (default `dark`).
- 2.4–2.6s per chapter leaves about 1.5s of hold to read the line.
- To reveal the next part already framed, time that beat's camera to land as the card starts to lift
  (`at: -0.45`) and its first spotlight / rail keys under the card (`at: -0.9`). Only do this when
  the camera's target node already exists at that cursor (check with `--nodes`); otherwise keep the
  camera inside the beat. With `layout: "band"` the stage stays visible, so moves under it show.

## Targets

Anything that points somewhere takes a `Target`:

- `{ kind: "node", node, fx, fy }`: a point in an iso node's footprint
- `{ kind: "dom", selector, fx, fy }`: a point in a DOM element (e.g. a chat bubble)
- `{ kind: "canvas", fx, fy }`, `{ kind: "fsNode", projectId, path }`, `{ kind: "rangeThumb", selector }`

Spotlights take `SpotTarget`s (`node` or `dom`, with optional `pad`).

## Components

`IsoMotionOverlay` renders everything. Each piece is also exported for reuse on its own: `Spotlight`,
`Flow`, `FlowLabel`, `StageRail`, `Callout`, `Leader`, `PartLabel`, `FocusRing`, `Ripple`, `Pointer`,
`Headline`, `Subtitle`, `RevealWords`, `ChapterCard` (+ `chapterKicker`), `TitleCard`, plus `highlightRust` for code
lines. Styles are in `iso-motion.css`, all prefixed `im-`.

## Adding a cut

1. Write `src/showcase/storyboards/<name>.ts` exporting a `StudioStoryboard` (`spec` + `recordingUrl`).
2. Register it in `storyboards/index.ts`.
3. Preview at `?showcase&cut=<name>` (`?showcase=hold` waits for a `play()` call).
4. Check framing with stills, then record:

```bash
node scripts/record-showcase.mjs --url http://127.0.0.1:5177 --cut <name> --stills /tmp/stills --at 6,12,18 --probe project:0,belt
```

```bash
node scripts/record-showcase.mjs --url http://127.0.0.1:5177 --cut <name>
```

Record from a frozen build (`vite build` + `vite preview`) when source files may change mid-capture,
since a hot reload during capture restarts the page.
