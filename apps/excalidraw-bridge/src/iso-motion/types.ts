// Spec + host contracts for iso-motion: descriptive animation for the anvil-iso engine.
//
// A `MotionSpec` is plain data describing what to show and when. An `IsoMotionHost` connects it
// to a running app: the iso viewport, an optional recorded event stream, and any app actions.
// The library itself knows nothing about the app it runs in.

// ---------------------------------------------------------------------------------------------
// Geometry & engine surface
// ---------------------------------------------------------------------------------------------

export interface Pt {
  x: number;
  y: number;
}

export interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** Iso canvas camera: pan in CSS px, zoom as a world-to-screen multiplier. */
export interface MotionCamera {
  panX: number;
  panY: number;
  zoom: number;
}

/** The slice of the anvil-iso viewport the library drives (`IsoViewportHandle` satisfies it). */
export interface IsoMotionViewport {
  setCamera(cam: MotionCamera): void;
  computeFitCamera(): MotionCamera | null;
  computeNodeCamera(nodeId: string, zoom: number, fx?: number, fy?: number): MotionCamera | null;
  /** Node footprint in canvas-local CSS px. */
  getNodeScreenRect(nodeId: string): Rect | null;
  /** Top-face centre of a filesystem-island block, canvas-local. */
  getFsNodeScreenPoint(projectId: string, path: string): Pt | null;
  /** Every node id in the scene. Optional; powers `__isoMotion.nodes()` for authoring. */
  listNodeIds?(): string[];
}

export interface IsoMotionHost {
  viewport(): IsoMotionViewport | null;
  /** Element the iso canvas renders into (camera size + canvas-relative placement). */
  canvas(): Element | null;
  /** Element whose top edge subtitles sit above (e.g. a timeline dock). Defaults to the canvas bottom. */
  subtitleFloor?(): Element | null;
  /** Recorded event stream driven by `spec.events`. */
  eventCount?(): number;
  /** Apply events[0..cursor). */
  seek?(cursor: number): void;
  /** Text of a recorded event, for typing cues that quote one. */
  eventText?(index: number): string;
  /** Write typed text into a named slot (e.g. a chat composer). */
  setText?(slot: string, text: string): void;
  /** Turn a named app action on/off for a `toggles` window (e.g. open a modal). */
  toggle?(action: string, on: boolean, args?: unknown): void;
  /** Per-frame hook for app-specific choreography, run after the library's own updates. */
  onFrame?(frame: { t: number; dt: number; continuous: boolean }): void;
}

// ---------------------------------------------------------------------------------------------
// Targets: anything a pointer, leader or label can point at
// ---------------------------------------------------------------------------------------------

export type Target =
  /** A point inside an iso node's footprint (`fx`/`fy` fractions, default centre). */
  | { kind: "node"; node: string; fx?: number; fy?: number }
  /** A point inside a DOM element's box. */
  | { kind: "dom"; selector: string; fx?: number; fy?: number }
  /** A fraction of the canvas pane. */
  | { kind: "canvas"; fx: number; fy: number }
  /** A filesystem-island block of an anvil-iso project. */
  | { kind: "fsNode"; projectId: string; path: string }
  /** The thumb of an `<input type="range">`. */
  | { kind: "rangeThumb"; selector: string };

export type Side = "left" | "right" | "above" | "below";

// ---------------------------------------------------------------------------------------------
// Spec
// ---------------------------------------------------------------------------------------------

export type CameraTarget =
  | { kind: "fit"; zoomMul: number }
  | {
      kind: "node";
      node: string;
      fallback?: string;
      zoom: number;
      /** Where the node centre sits in the canvas, as a fraction of its width / height. */
      fx: number;
      fy: number;
    };

export interface CameraShot {
  /** Time the camera arrives on this target. */
  at: number;
  /** Seconds spent travelling from the previous shot (ends at `at`). */
  move: number;
  target: CameraTarget;
  /** Gentle push-in while holding, as zoom fraction per second. */
  drift: number;
}

export interface TextCue {
  slot: string;
  /** Literal text, or the text of a recorded event. */
  text: string | { event: number };
  start: number;
  /** When typing finishes (ignored for pastes). */
  end: number;
  /** Text clears here; a ripple plays on `submit` unless a pointer click lands within 0.2s. */
  sendAt: number;
  mode: "type" | "paste";
  submit?: Target;
}

export interface CaptionCue {
  start: number;
  end: number;
  kicker?: string;
  text: string;
}

export interface CalloutLink {
  to: Target;
  /** Plain-language name pinned beside the target once the leader lands. */
  label?: string;
  labelSide?: Side;
}

export interface CalloutLine {
  code: string;
  link?: CalloutLink;
}

export interface CalloutSection {
  /** `labeled`: small accent label + file; `window`: editor-window chrome with the file name. */
  chrome: "labeled" | "window";
  label: string;
  file?: string;
  accent?: string;
  lines: CalloutLine[];
}

export interface CalloutCue {
  id: string;
  start: number;
  end: number;
  /** Top-left inside the canvas pane (px). */
  x: number;
  y: number;
  width: number;
  kicker?: string;
  title?: string;
  sections: CalloutSection[];
}

export interface PointerKey {
  t: number;
  at: Target;
  opacity: number;
}

export interface ToggleCue {
  action: string;
  args?: unknown;
  start: number;
  end: number;
}

/** Fade (and optionally slide) a DOM element on the motion clock, e.g. a modal opened by a toggle. */
export interface DomFadeCue {
  selector: string;
  start: number;
  end: number;
  fadeIn?: number;
  fadeOut?: number;
  slideX?: number;
  scaleFrom?: number;
}

/** A leader between two targets, e.g. from a block on the canvas to the panel describing it. */
export interface LinkCue {
  from: Target;
  to: Target;
  start: number;
  end: number;
  color?: string;
}

export interface FocusRingCue {
  selector: string;
  start: number;
  end: number;
}

/** A part to keep lit under a spotlight: an iso node's footprint or a DOM element's box. */
export type SpotTarget =
  | { kind: "node"; node: string; pad?: number }
  | { kind: "dom"; selector: string; pad?: number };

/**
 * Dim everything except the focused parts. Keys crossfade (0.4s) from one focus set to the next,
 * so consecutive beats hand the light over without the dim flickering off.
 */
export interface SpotlightTrack {
  start: number;
  end: number;
  /** Default darkness of the dimmed area, 0–1 (0.4 when omitted). */
  dim?: number;
  keys: { at: number; focus: SpotTarget[]; dim?: number }[];
}

/** An animated arrow with travelling packets: something moving from one part to another. */
export interface FlowCue {
  from: Target;
  to: Target;
  start: number;
  end: number;
  /** What is moving, pinned at the arrow's midpoint (e.g. "m1", "6 clauses"). */
  label?: string;
  color?: string;
  /** Sideways bow as a fraction of the arrow's length (default 0.18; negative bows the other way). */
  bend?: number;
  /** Packets in flight at once (default 2). */
  packets?: number;
}

/** A strip of pipeline stages across the top of the canvas; keys say which are active. */
export interface StageRailSpec {
  start: number;
  end: number;
  steps: { id: string; label: string }[];
  keys: { at: number; active: string[] }[];
}

export interface TitleCardSpec {
  start: number;
  kicker: string;
  headline: string;
  sub?: string;
  /** Numbered steps, or a name → verb flow line. */
  style: "steps" | "flow";
  steps: { name: string; verb?: string }[];
  footer?: string;
}

/**
 * An interstitial between beats: the whole pipeline as a chain, finished steps ticked and the
 * step(s) coming up popped forward, under a big headline. Wipes in from below and out through the
 * top over the last moments of its window.
 */
export interface ChapterCardSpec {
  start: number;
  end: number;
  steps: { name: string; verb?: string }[];
  /** Index, or indices, of the step(s) this chapter introduces. */
  focus: number | number[];
  /** Steps shown as finished (default: every step before the first focused one). */
  done?: number[];
  /** Small line over the headline (default "Step 3 of 7" / "Steps 1–2 of 7"). */
  kicker?: string;
  /** Default: the focused step names joined with " + ". */
  headline?: string;
  sub?: string;
  /** `full` (default) covers the whole viewport; `band` is a strip across the middle. */
  layout?: "full" | "band";
  /** `dark` (default) or `light` (matches the title card). */
  tone?: "dark" | "light";
}

export interface MotionSpec {
  id: string;
  title: string;
  duration: number;
  /** `headline`: caption card over the canvas; `subtitle`: centred subtitles above the floor. */
  captionStyle: "headline" | "subtitle";
  /** Event cursor keys (`[t, cursor]`), applied through `host.seek`. */
  events?: { keys: [number, number][]; easeAbove?: number };
  text?: TextCue[];
  camera: CameraShot[];
  captions?: CaptionCue[];
  callouts?: CalloutCue[];
  pointer?: { keys: PointerKey[]; clicks?: number[]; holds?: { start: number; end: number }[] };
  toggles?: ToggleCue[];
  domFades?: DomFadeCue[];
  links?: LinkCue[];
  focusRings?: FocusRingCue[];
  spotlight?: SpotlightTrack;
  flows?: FlowCue[];
  stageRail?: StageRailSpec;
  chapters?: ChapterCardSpec[];
  titleCard?: TitleCardSpec;
}
