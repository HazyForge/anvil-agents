import type { MotionSpec } from "../../iso-motion";
import { COMPOSER, SEND_BUTTON } from "../studioTargets";
import type { StudioStoryboard } from "./types";

/**
 * "Mixed-Batch Categorizer Conveyor & Splitter" showcase cut (~18s), played via `?showcase&cut=conveyor`.
 *
 * Plays slow, deterministic conveyor travel from a recorded 5-clause mixed fixture on its own clock
 * (zero side effects, zero model reruns):
 *   #0–1  pulsecheck seeded
 *   #2    mixed user message sent
 *   #3–5  burst flushed → Categorizer LLM cuts 5 clauses
 *   #6–10 5 ClauseRouted blocks (Q, ?, Project A, +Project B, Fluff) ride one trunk -> Splitter -> branch belts
 *   #11   notes-cli floor placed (deterministic registration; green LLM box stays idle!)
 *   #12–25 real ResponderStarted / Tool calls / ResponderCompleted / OutboundDelivered
 */
const spec: MotionSpec = {
  id: "conveyor",
  title: "Categorizer Conveyor & Splitter",
  duration: 18.0,
  captionStyle: "subtitle",

  events: {
    keys: [
      [0.0, 2], // pulsecheck already on floor
      [1.4, 2],
      [1.45, 3], // mixed message sent
      [2.2, 5], // burst flushed → Categorizer LLM calling
      [3.5, 5],
      [3.6, 6], // BurstCategorized (5 clauses)
      // Stagger all 5 ClauseRouted events onto the single trunk belt so the viewer sees the mixed stream!
      [3.9, 7], // c0: Q (general)
      [4.7, 8], // c1: ? (unsure)
      [5.5, 9], // c2: A+ (pulsecheck)
      [6.3, 10], // c3: +B (notes-cli new_project)
      [7.0, 11], // c4: ⊘ (fluff)
      [7.6, 12], // ProjectUpserted (notes-cli floor arrives cleanly around its reserved in-dock!)
      // Wait until blocks physically enter their docks before real factory LLM calls start
      [11.2, 12],
      [11.5, 18], // Q AI, ? Lookback AI, pulsecheck AI light up their green active-model boxes
      [14.2, 22], // wi-2 queued on pulsecheck, Q completes
      [15.4, 26], // Lookback & pulsecheck complete, composed Markdown reply lands in Chat
      [18.0, 26],
    ],
  },

  text: [
    { slot: COMPOSER, text: { event: 2 }, start: 0.25, end: 1.25, sendAt: 1.45, mode: "type", submit: SEND_BUTTON },
  ],

  camera: [
    // Start framed across Categorizer, Splitter, Q AI, ? Lookback AI, Fluff Bin & Project A
    { at: 0.0, move: 0.0, target: { kind: "node", node: "router_splitter", zoom: 0.72, fx: 0.56, fy: 0.42 }, drift: 0.008 },
    // Glide slightly closer onto the trunk + deterministic splitter as the 5 mixed blocks sort into branches
    { at: 4.4, move: 1.2, target: { kind: "node", node: "router_splitter", zoom: 0.86, fx: 0.56, fy: 0.36 }, drift: 0.006 },
    // Pull back cleanly to show simultaneous branch travel, dock arrivals, factory entries & green LLM activation
    { at: 8.8, move: 1.4, target: { kind: "fit", zoomMul: 0.98 }, drift: 0.006 },
    { at: 18.0, move: 0.0, target: { kind: "fit", zoomMul: 0.98 }, drift: 0.004 },
  ],

  captions: [
    { start: 0.2, end: 2.3, kicker: "Categorizer Conveyor", text: "One mixed chat burst enters the Cutter & Categorizer." },
    { start: 2.4, end: 4.1, text: "The Categorizer LLM cuts it into 5 typed clauses — then plain code takes over." },
    { start: 4.2, end: 7.4, text: "All 5 blocks ride one mixed trunk out of the output dock into the Router Splitter." },
    { start: 7.5, end: 11.1, text: "The splitter sorts by resolved type into branch belts: Q, ?, Projects A & B, and Fluff." },
    { start: 11.2, end: 14.5, text: "Blocks arrive at each input dock and enter the factory — green LLM boxes light up only when an AI runs." },
    { start: 14.6, end: 17.8, text: "notes-cli registers without an LLM call; Q, ? Lookback, and pulsecheck answer cleanly." },
  ],
};

export const CONVEYOR_SPLIT: StudioStoryboard = {
  spec,
  recordingUrl: "/recordings/mixed-conveyor-fixture.json",
  conveyor: {
    beltCellsPerSec: 8.5,
    dockHoldSec: 0.55,
    entrySec: 0.75,
    burstStaggerSec: 0.45,
  },
};
