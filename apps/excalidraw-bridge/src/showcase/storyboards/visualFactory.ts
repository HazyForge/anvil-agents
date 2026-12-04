import type { CalloutCue, MotionSpec, Target } from "../../iso-motion";
import { COMPOSER, DOCK, SEND_BUTTON, SLIDER } from "../studioTargets";
import { DIFF_ACTION } from "../studioHost";
import type { StudioStoryboard } from "./types";

/**
 * "Visual Factory" promo cut (~27s): a chat types itself, the Rust → WASM factory builds, code
 * cards are pinned to the parts they drive, a file block opens its recorded diff, and the
 * timeline is scrubbed back and forth. Play with `?showcase&cut=promo`.
 */

const node = (id: string, fx: number, fy: number): Target => ({ kind: "node", node: id, fx, fy });

const codeCard = (
  id: string,
  start: number,
  end: number,
  file: string,
  lines: CalloutCue["sections"][number]["lines"]
): CalloutCue => ({
  id,
  start,
  end,
  x: 26,
  y: 150,
  width: 548,
  sections: [{ chrome: "window", label: "Rust", file, lines }],
});

const MAIN_RS: Target = { kind: "fsNode", projectId: "pulsecheck", path: "src/main.rs" };
const DIFF = { open: 15.36, close: 17.15 };

const spec: MotionSpec = {
  id: "promo",
  title: "Visual factory (promo)",
  duration: 27,
  captionStyle: "headline",

  events: {
    keys: [
      [0, 0],
      [2.45, 0],
      [2.46, 1], // m1 sent
      [2.85, 1],
      [5.2, 19], // burst flushed → categorizer → "? Clarify" answer delivered (event 18)
      [6.45, 19],
      [6.46, 20], // m3 sent (typed)
      [6.95, 20],
      [6.96, 21], // m4 sent (pasted) — rapid self-correction burst
      [7.35, 21],
      [10.3, 57], // routes fly → pulsecheck floor placed → tasks wi-1 / wi-2 stacked
      [10.9, 57],
      [11.55, 80],
      [11.95, 80],
      [11.96, 81], // m5 sent (pasted) mid-build
      [12.1, 81],
      [14.35, 231], // builders, FS tree, file edits, wi-1 done, reply delivered
      [17.75, 231],
      [18.75, 364], // scrub → end of the run (all three tasks done)
      [19.05, 364],
      [20.05, 3], // rewind: the factory un-builds
      [20.35, 3],
      [21.75, 364], // and replays forward deterministically
      [27, 364],
    ],
  },

  text: [
    { slot: COMPOSER, text: { event: 0 }, start: 0.55, end: 2.15, sendAt: 2.45, mode: "type", submit: SEND_BUTTON },
    { slot: COMPOSER, text: { event: 19 }, start: 5.5, end: 6.3, sendAt: 6.45, mode: "type", submit: SEND_BUTTON },
    { slot: COMPOSER, text: { event: 20 }, start: 6.62, end: 6.62, sendAt: 6.95, mode: "paste", submit: SEND_BUTTON },
    { slot: COMPOSER, text: { event: 80 }, start: 11.62, end: 11.62, sendAt: 11.95, mode: "paste", submit: SEND_BUTTON },
  ],

  camera: [
    { at: 0, move: 0, target: { kind: "fit", zoomMul: 0.97 }, drift: 0.018 },
    { at: 3.75, move: 1.15, target: { kind: "node", node: "history", zoom: 1.15, fx: 0.6, fy: 0.62 }, drift: 0.012 },
    { at: 8.75, move: 1.35, target: { kind: "node", node: "project:0", zoom: 1.32, fx: 0.67, fy: 0.5 }, drift: 0.012 },
    {
      at: 12.1,
      move: 1.2,
      target: { kind: "node", node: "fs:pulsecheck", fallback: "project:0", zoom: 1.3, fx: 0.6, fy: 0.5 },
      drift: 0.01,
    },
    // Inspect: slide the FS island left so the docked diff can open on the right.
    {
      at: 15.2,
      move: 0.75,
      target: { kind: "node", node: "fs:pulsecheck", fallback: "project:0", zoom: 1.42, fx: 0.21, fy: 0.62 },
      drift: 0.008,
    },
    { at: 18.05, move: 0.95, target: { kind: "fit", zoomMul: 1.0 }, drift: 0.006 },
  ],

  captions: [
    { start: 0.15, end: 2.75, kicker: "Anvil Agents · Iso Studio", text: "Attach a picture to your code." },
    { start: 2.9, end: 5.45, kicker: "01 · Draw", text: "Draw a part once. Bind it to a Rust type." },
    { start: 5.55, end: 7.4, kicker: "02 · Bind", text: "Wire events to parts — every message lands as geometry." },
    {
      start: 7.5,
      end: 10.85,
      kicker: "03 · Route",
      text: "The AI reads the same picture: routes, stacks, and the code behind them.",
    },
    { start: 10.95, end: 14.4, kicker: "04 · Build", text: "Watch it build — files, tests and checkpoints become geometry." },
    { start: 14.5, end: 17.15, kicker: "05 · Inspect", text: "Click the picture, get the code. Every block links to its real diff." },
    { start: 17.3, end: 22.1, kicker: "06 · Scrub", text: "Scrub time. Every frame replays from real events, Rust → WASM." },
  ],

  callouts: [
    codeCard("parts", 2.95, 5.45, "crates/anvil-iso/src/parts.rs", [
      { code: "// each drawn Excalidraw part is a typed Rust value" },
      { code: "iso_part_catalog! {" },
      { code: '    Message => ("anvil-part-26", "message", "moving"),', link: { to: node("history", 0.72, 0.3) } },
      { code: '    Crate   => ("anvil-part-32", "crate", "moving"),', link: { to: node("history", 0.22, 0.48) } },
      { code: '    LlmGem  => ("anvil-part-36", "LLM", "machines"),', link: { to: node("belt", 0.62, 0.42) } },
      { code: "    // … 82 parts from anvil-agents-parts.excalidrawlib" },
      { code: "}" },
    ]),
    codeCard("rules-message", 5.55, 7.4, "crates/anvil-iso/src/rules.rs", [
      { code: "iso_behaviors! {" },
      { code: "    on MessageStored => [" },
      { code: '        StackZ(HistoryStack, Message, label = "m{seq}"),', link: { to: node("history", 0.72, 0.3) } },
      { code: '        FillCrate(BurstCrate, Message, label = "m{seq}"),', link: { to: node("history", 0.22, 0.48) } },
      { code: "    ]," },
      { code: "    on BurstFlushed => [" },
      { code: '        SlideOnBelt(BurstBelt, Bundle, label = "B{burst_seq} …"),', link: { to: node("belt", 0.12, 0.45) } },
      { code: "    ]," },
      { code: "}" },
    ]),
    codeCard("rules-project", 8.75, 10.85, "crates/anvil-iso/src/rules.rs", [
      { code: "on ProjectUpserted => [" },
      { code: '    PlaceFloor(ProjectFloor, FloorPurple, label = "{name}"),', link: { to: node("project:0", 0.3, 0.55) } },
      { code: "]," },
      { code: "on WorkQueued => [" },
      { code: '    StackZ(ProjectStack, Request, label = "{work_id}: {title}"),', link: { to: node("project:0", 0.55, 0.35) } },
      { code: "]," },
    ]),
  ],

  pointer: {
    keys: [
      { t: 1.55, at: { kind: "canvas", fx: 0.92, fy: 0.78 }, opacity: 0 },
      { t: 1.75, at: { kind: "canvas", fx: 0.94, fy: 0.8 }, opacity: 1 },
      { t: 2.35, at: SEND_BUTTON, opacity: 1 },
      { t: 2.7, at: SEND_BUTTON, opacity: 1 },
      { t: 2.95, at: SEND_BUTTON, opacity: 0 },

      { t: 14.55, at: { kind: "canvas", fx: 0.62, fy: 0.42 }, opacity: 0 },
      { t: 14.75, at: { kind: "canvas", fx: 0.6, fy: 0.44 }, opacity: 1 },
      { t: 15.25, at: MAIN_RS, opacity: 1 },
      { t: 15.65, at: MAIN_RS, opacity: 1 },
      { t: 15.9, at: MAIN_RS, opacity: 0 },

      { t: 17.2, at: { kind: "canvas", fx: 0.6, fy: 0.78 }, opacity: 0 },
      { t: 17.4, at: { kind: "canvas", fx: 0.58, fy: 0.8 }, opacity: 1 },
      { t: 17.7, at: SLIDER, opacity: 1 },
      { t: 21.85, at: SLIDER, opacity: 1 },
      { t: 22.15, at: SLIDER, opacity: 0 },
    ],
    clicks: [2.4, 15.32],
    holds: [{ start: 17.7, end: 21.7 }],
  },

  // Inspect beat: open the real visual-diff modal (docked right by showcase CSS), fade it on the
  // motion clock, and link it back to the block that was clicked.
  toggles: [{ action: DIFF_ACTION, args: { projectId: "pulsecheck", path: "src/main.rs" }, start: DIFF.open, end: DIFF.close }],
  domFades: [
    { selector: ".diff-modal-backdrop", start: DIFF.open, end: DIFF.close },
    { selector: ".diff-modal-card", start: DIFF.open, end: DIFF.close, slideX: 18, scaleFrom: 0.97 },
  ],
  links: [
    {
      from: MAIN_RS,
      to: { kind: "dom", selector: ".diff-modal-card", fx: 0, fy: 0.04 },
      start: DIFF.open,
      end: DIFF.close,
    },
  ],

  focusRings: [{ selector: DOCK, start: 17.5, end: 22.1 }],

  titleCard: {
    start: 22.25,
    kicker: "Anvil Agents · Iso Studio",
    headline: "Make yourself your own visual factory.",
    sub: "Reasoning about code can be better — and more accessible.",
    style: "steps",
    steps: [{ name: "Draw the parts" }, { name: "Bind them to Rust" }, { name: "Let the AI see the links" }],
    footer: "Anvil Agents · local-first agent harness in Rust",
  },
};

export const VISUAL_FACTORY: StudioStoryboard = {
  spec,
  recordingUrl: "/recordings/real-full-lifecycle.json",
};
