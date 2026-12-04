// Authoring helpers: write a storyboard beat by beat instead of track by track.
//
// A `BeatPlan` holds everything that happens in one beat (camera, captions, spotlight, flows,
// code card, typing, pointer…) with times relative to the beat's start. `composeBeats` flattens
// the plans into the absolute-time tracks a `MotionSpec` takes. Re-timing a beat in `sequence()`
// moves everything inside it.

import type { Beat } from "./timeline";
import type {
  CalloutCue,
  CalloutLine,
  CalloutSection,
  CameraShot,
  CaptionCue,
  ChapterCardSpec,
  FlowCue,
  FocusRingCue,
  MotionSpec,
  PointerKey,
  Side,
  SpotlightTrack,
  SpotTarget,
  StageRailSpec,
  Target,
  TextCue,
} from "./types";

// ---------------------------------------------------------------------------------------------
// Targets
// ---------------------------------------------------------------------------------------------

/** A point in an iso node's footprint (default: centre, slightly above the middle). */
export const nodeAt = (node: string, fx = 0.5, fy = 0.45): Target => ({ kind: "node", node, fx, fy });

/** A point in a DOM element's box. */
export const domAt = (selector: string, fx = 0.5, fy = 0.5): Target => ({ kind: "dom", selector, fx, fy });

/** Keep an iso node lit under the spotlight. */
export const spotNode = (node: string, pad?: number): SpotTarget => ({ kind: "node", node, pad });

/** Keep a DOM element lit under the spotlight. */
export const spotDom = (selector: string, pad?: number): SpotTarget => ({ kind: "dom", selector, pad });

// ---------------------------------------------------------------------------------------------
// Code callouts
// ---------------------------------------------------------------------------------------------

/** A code line whose leader points at a part, with a plain-language label pinned beside it. */
export const linked = (code: string, to: Target, label: string, labelSide: Side = "right"): CalloutLine => ({
  code,
  link: { to, label, labelSide },
});

/** A titled block of code lines inside a callout. Plain strings become unlinked lines. */
export function codeSection(
  head: { label: string; file?: string; accent?: string; chrome?: CalloutSection["chrome"] },
  lines: (string | CalloutLine)[]
): CalloutSection {
  return {
    chrome: head.chrome ?? "labeled",
    label: head.label,
    file: head.file,
    accent: head.accent,
    lines: lines.map((l) => (typeof l === "string" ? { code: l } : l)),
  };
}

// ---------------------------------------------------------------------------------------------
// Beat plans
// ---------------------------------------------------------------------------------------------

/** All times are seconds after the beat starts (negative is allowed, e.g. a pointer fading in). */
export interface BeatPlan {
  beat: Beat;
  /** Event-cursor keys `[dt, cursor]`. */
  events?: [number, number][];
  /** Typing / pasting cues (`start`, `end`, `sendAt` relative). */
  text?: TextCue[];
  /** Camera shot arriving at `at` (default 1.0). */
  camera?: Omit<CameraShot, "at"> & { at?: number };
  /** Captions end 0.15s before the next one starts (or the beat ends) unless `until` is given. */
  captions?: { at: number; until?: number; text: string; kicker?: string }[];
  spotlight?: { at: number; focus: SpotTarget[]; dim?: number }[];
  rail?: { at: number; active: string[] }[];
  /** Flows run until 0.1s before the beat ends unless `until` is given. */
  flows?: (Omit<FlowCue, "start" | "end"> & { at: number; until?: number })[];
  /** Code card from `at` (default 1.0) until 0.1s before the beat ends; layout comes from `cardLayout`. */
  card?: Omit<CalloutCue, "start" | "end" | "x" | "y" | "width"> &
    Partial<Pick<CalloutCue, "x" | "y" | "width">> & { at?: number; until?: number };
  pointer?: PointerKey[];
  clicks?: number[];
  holds?: { start: number; end: number }[];
  focusRings?: FocusRingCue[];
  /** Chapter card from `at` (default 0) to `until` (default the beat's end). */
  chapter?: Omit<ChapterCardSpec, "start" | "end"> & { at?: number; until?: number };
}

export interface ComposedBeats {
  /** Spread into a `MotionSpec`: only non-empty tracks are present. */
  tracks: Partial<
    Pick<
      MotionSpec,
      "events" | "text" | "camera" | "captions" | "flows" | "callouts" | "pointer" | "focusRings" | "chapters"
    >
  >;
  /** Keys for `spec.spotlight` (set its own start / end / dim). */
  spotlightKeys: SpotlightTrack["keys"];
  /** Keys for `spec.stageRail` (set its own start / end / steps). */
  railKeys: StageRailSpec["keys"];
}

const CAPTION_GAP = 0.15;
const TAIL = 0.1;

/** Flatten beat plans into absolute-time tracks. Plans may be given in any order. */
export function composeBeats(
  plans: BeatPlan[],
  opts: { cardLayout?: Pick<CalloutCue, "x" | "y" | "width"> } = {}
): ComposedBeats {
  const events: [number, number][] = [];
  const text: TextCue[] = [];
  const camera: CameraShot[] = [];
  const captions: CaptionCue[] = [];
  const flows: FlowCue[] = [];
  const callouts: CalloutCue[] = [];
  const pointerKeys: PointerKey[] = [];
  const clicks: number[] = [];
  const holds: { start: number; end: number }[] = [];
  const focusRings: FocusRingCue[] = [];
  const chapters: ChapterCardSpec[] = [];
  const spotlightKeys: SpotlightTrack["keys"] = [];
  const railKeys: StageRailSpec["keys"] = [];

  const ordered = [...plans].sort((a, b) => a.beat.start - b.beat.start);
  for (const p of ordered) {
    const b = p.beat;
    const at = b.at;
    const tail = b.end - TAIL;

    for (const [dt, cursor] of p.events ?? []) events.push([at(dt), cursor]);
    for (const cue of p.text ?? []) text.push({ ...cue, start: at(cue.start), end: at(cue.end), sendAt: at(cue.sendAt) });
    if (p.camera) {
      const { at: arrive = 1.0, ...shot } = p.camera;
      camera.push({ ...shot, at: at(arrive) });
    }

    const caps = p.captions ?? [];
    caps.forEach((c, i) => {
      const next = caps[i + 1];
      const end = c.until !== undefined ? at(c.until) : next ? at(next.at - CAPTION_GAP) : b.end - CAPTION_GAP;
      captions.push({ start: at(c.at), end, text: c.text, ...(c.kicker ? { kicker: c.kicker } : {}) });
    });

    for (const k of p.spotlight ?? []) spotlightKeys.push({ ...k, at: at(k.at) });
    for (const k of p.rail ?? []) railKeys.push({ ...k, at: at(k.at) });

    for (const f of p.flows ?? []) {
      const { at: start, until, ...cue } = f;
      flows.push({ ...cue, start: at(start), end: until !== undefined ? at(until) : tail });
    }

    if (p.card) {
      const { at: start = 1.0, until, ...cue } = p.card;
      const layout = { ...opts.cardLayout, ...pick(cue, ["x", "y", "width"]) };
      if (layout.x === undefined || layout.y === undefined || layout.width === undefined) {
        throw new Error(`card "${cue.id}" needs x / y / width (or composeBeats({ cardLayout }))`);
      }
      callouts.push({
        ...cue,
        x: layout.x,
        y: layout.y,
        width: layout.width,
        start: at(start),
        end: until !== undefined ? at(until) : tail,
      });
    }

    for (const k of p.pointer ?? []) pointerKeys.push({ ...k, t: at(k.t) });
    for (const c of p.clicks ?? []) clicks.push(at(c));
    for (const h of p.holds ?? []) holds.push({ start: at(h.start), end: at(h.end) });
    for (const r of p.focusRings ?? []) focusRings.push({ ...r, start: at(r.start), end: at(r.end) });
    if (p.chapter) {
      const { at: start = 0, until, ...card } = p.chapter;
      chapters.push({ ...card, start: at(start), end: until !== undefined ? at(until) : b.end });
    }
  }

  const byTime = <T>(key: (v: T) => number) => (a: T, b: T) => key(a) - key(b);
  events.sort(byTime((k) => k[0]));
  pointerKeys.sort(byTime((k) => k.t));
  spotlightKeys.sort(byTime((k) => k.at));
  railKeys.sort(byTime((k) => k.at));
  camera.sort(byTime((s) => s.at));

  const tracks: ComposedBeats["tracks"] = {};
  if (events.length) tracks.events = { keys: events };
  if (text.length) tracks.text = text;
  if (camera.length) tracks.camera = camera;
  if (captions.length) tracks.captions = captions;
  if (flows.length) tracks.flows = flows;
  if (callouts.length) tracks.callouts = callouts;
  if (pointerKeys.length) {
    tracks.pointer = { keys: pointerKeys };
    if (clicks.length) tracks.pointer.clicks = clicks;
    if (holds.length) tracks.pointer.holds = holds;
  }
  if (focusRings.length) tracks.focusRings = focusRings;
  if (chapters.length) tracks.chapters = chapters;
  return { tracks, spotlightKeys, railKeys };
}

function pick<T extends object, K extends keyof T>(obj: T, keys: K[]): Partial<Pick<T, K>> {
  const out: Partial<Pick<T, K>> = {};
  for (const k of keys) {
    if (obj[k] !== undefined) out[k] = obj[k];
  }
  return out;
}
