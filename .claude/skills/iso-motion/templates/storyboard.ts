// Starter storyboard for an iso-motion cut. Copy to
//   apps/excalidraw-bridge/src/showcase/storyboards/<camelName>.ts
// register it in storyboards/index.ts, then replace every TODO.
// Node ids: `record-showcase.mjs --stills <dir> --at <t> --nodes`. Event indices and chat ids:
// `recording-events.mjs <recording> [--chat]`. Seeking applies events[0..cursor), so key cursor i + 1
// to show event #i.

import {
  codeSection,
  composeBeats,
  linked,
  nodeAt as node,
  sequence,
  spotDom,
  spotNode as lit,
  type Beat,
  type BeatPlan,
  type CalloutLine,
  type MotionSpec,
} from "../../iso-motion";
import { COMPOSER, DOCK, SEND_BUTTON, SLIDER, bubble, bubbleSelector } from "../studioTargets";
import type { StudioStoryboard } from "./types";

/**
 * TODO title (~Ns). TODO: what the viewer should understand by the end, in one sentence.
 *
 * Recording: public/recordings/TODO.json. Key events:
 *   #0 TODO · #N TODO
 */

// One idea per beat. Re-timing a beat here shifts everything after it.
// `ch*` beats are optional chapter cards ("Step 2 of 2"): delete a beat and its plan to drop one.
const { beats: B, end: DURATION } = sequence([
  ["intro", 3.6],
  ["partA", 5.0],
  ["chB", 2.4],
  ["partB", 5.0],
  ["replay", 4.6],
  ["title", 4.4],
]);
const { intro, partA, chB, partB, replay, title } = B;

// The parts in order, shared by the chapter cards and the end card.
const PARTS = [
  { name: "TODO part A", verb: "does" },
  { name: "TODO part B", verb: "does" },
];
const chapter = (beat: Beat, focus: number | number[], sub: string): BeatPlan => ({
  beat,
  chapter: { steps: PARTS, focus, sub },
});
// For a part after a chapter: switch spotlight / rail under the card, land the camera as it lifts.
const UNDER_CARD = -0.9;
const AS_CARD_LIFTS = -0.45;

// TODO node ids from `--nodes`.
const A = "TODO_node_a";
const B_NODE = "TODO_node_b";

const code = (file: string, lines: (string | CalloutLine)[]) =>
  codeSection({ label: "The code", file, accent: "#fb923c" }, lines);
const litBubble = (chatId: string) => spotDom(bubbleSelector(chatId));

const beats = composeBeats(
  [
    {
      beat: intro,
      events: [
        [0, 0],
        [2.75, 0],
        [2.76, 1], // TODO: first message sent
      ],
      text: [{ slot: COMPOSER, text: { event: 0 }, start: 0.5, end: 2.3, sendAt: 2.75, mode: "type", submit: SEND_BUTTON }],
      camera: { at: 0, move: 0, target: { kind: "fit", zoomMul: 0.97 }, drift: 0.014 },
      captions: [{ at: 0.2, kicker: "TODO kicker", text: "TODO: the promise of this video in one line." }],
      rail: [{ at: 0.3, active: ["chat"] }],
      pointer: [
        { t: 1.6, at: { kind: "canvas", fx: 0.92, fy: 0.78 }, opacity: 0 },
        { t: 1.8, at: { kind: "canvas", fx: 0.94, fy: 0.8 }, opacity: 1 },
        { t: 2.6, at: SEND_BUTTON, opacity: 1 },
        { t: 2.95, at: SEND_BUTTON, opacity: 1 },
        { t: 3.2, at: SEND_BUTTON, opacity: 0 },
      ],
      clicks: [2.7],
    },

    // The beat recipe: spotlight (+0.1) → flows (+0.15…0.45) → camera arrives (+1.0) → card (+1.0).
    {
      beat: partA,
      events: [
        [0.3, 1],
        [2.0, 10], // TODO
      ],
      camera: { move: 1.2, target: { kind: "node", node: A, zoom: 1.2, fx: 0.68, fy: 0.5 }, drift: 0.01 },
      captions: [
        { at: 0.15, text: "TODO: what this part does, in plain words." },
        { at: 2.6, text: "TODO: what just happened because of it." },
      ],
      spotlight: [{ at: 0.1, focus: [lit(A), litBubble("m1")] }],
      rail: [{ at: 0.15, active: ["a"] }],
      flows: [{ at: 0.15, from: bubble("m1"), to: node(A), label: "TODO what moves" }],
      card: {
        id: "partA",
        kicker: "TODO part name",
        title: "TODO: its job in a few words",
        sections: [code("TODO/path/file.rs", ["// TODO comment", linked("TODO real line", node(A), "TODO part label")])],
      },
    },

    chapter(chB, 1, "TODO: part B's job in about 7 words."),

    {
      beat: partB,
      events: [
        [0.2, 10],
        [3.0, 30], // TODO
      ],
      // Landing under the chapter card needs B_NODE to exist by then (check `--nodes`); if this
      // beat's events create it, drop `at` so the camera arrives at +1.0 instead.
      camera: { at: AS_CARD_LIFTS, move: 1.2, target: { kind: "node", node: B_NODE, zoom: 1.2, fx: 0.68, fy: 0.5 }, drift: 0.01 },
      captions: [{ at: 0.15, text: "TODO" }],
      spotlight: [{ at: UNDER_CARD, focus: [lit(A), lit(B_NODE)] }],
      rail: [{ at: UNDER_CARD, active: ["b"] }],
      flows: [{ at: 0.3, from: node(A), to: node(B_NODE), label: "TODO" }],
      card: {
        id: "partB",
        kicker: "TODO part name",
        title: "TODO",
        sections: [code("TODO/path/file.rs", [linked("TODO real line", node(B_NODE), "TODO part label")])],
      },
    },

    {
      beat: replay,
      events: [
        [0.4, 30],
        [1.4, 100], // TODO: last event + 1
        [1.8, 100],
        [2.8, 3], // rewind
        [3.1, 3],
        [4.3, 100], // replay
      ],
      camera: { move: 1.1, target: { kind: "fit", zoomMul: 1.0 }, drift: 0.006 },
      captions: [{ at: 0.15, text: "TODO: everything is redrawn from the event log, so any moment can be replayed." }],
      spotlight: [{ at: 0.1, focus: [{ kind: "dom", selector: DOCK }], dim: 0.3 }],
      rail: [{ at: 0.1, active: [] }],
      pointer: [
        { t: -0.1, at: { kind: "canvas", fx: 0.6, fy: 0.8 }, opacity: 0 },
        { t: 0.1, at: { kind: "canvas", fx: 0.58, fy: 0.82 }, opacity: 1 },
        { t: 0.4, at: SLIDER, opacity: 1 },
        { t: 4.3, at: SLIDER, opacity: 1 },
        { t: 4.6, at: SLIDER, opacity: 0 },
      ],
      holds: [{ start: 0.4, end: 4.2 }],
      focusRings: [{ selector: DOCK, start: 0.2, end: 4.55 }],
    },

    { beat: title, events: [[title.duration, 100]] }, // TODO: same cursor as the replay's end
  ],
  { cardLayout: { x: 22, y: 64, width: 556 } }
);

const spec: MotionSpec = {
  id: "TODO-cut-id", // must match the key in storyboards/index.ts
  title: "TODO",
  duration: DURATION,
  captionStyle: "subtitle",
  camera: [],
  ...beats.tracks,

  spotlight: { start: partA.start, end: replay.end - 0.1, dim: 0.42, keys: beats.spotlightKeys },
  stageRail: {
    start: 0.2,
    end: title.start + 0.1,
    steps: [
      { id: "chat", label: "Chat" },
      { id: "a", label: "TODO part A" },
      { id: "b", label: "TODO part B" },
    ],
    keys: beats.railKeys,
  },

  titleCard: {
    start: title.start,
    kicker: "TODO kicker",
    headline: "TODO headline.",
    sub: "TODO one-line takeaway.",
    style: "flow",
    steps: PARTS,
  },
};

export const TODO_STORYBOARD: StudioStoryboard = {
  spec,
  recordingUrl: "/recordings/TODO.json",
};
