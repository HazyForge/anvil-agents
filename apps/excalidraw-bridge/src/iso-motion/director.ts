// The director: one clock that drives the engine (events, camera, host actions) and produces the
// overlay frame. Play it live with requestAnimationFrame, or step it under a virtual clock to
// record video (see scripts/record-showcase.mjs).

import { useEffect, useRef } from "react";

import { cameraAt } from "./camera";
import { elementRect, resolveTarget, toRect } from "./targets";
import {
  clamp01,
  easeInOutCubic,
  easeOutCubic,
  keyIndexAt,
  lerp,
  sampleIntKeys,
  windowOpacity,
} from "./timeline";
import type {
  CalloutSection,
  ChapterCardSpec,
  IsoMotionHost,
  MotionSpec,
  Pt,
  Rect,
  Side,
  SpotTarget,
  Target,
  TextCue,
  TitleCardSpec,
} from "./types";

// ---------------------------------------------------------------------------------------------
// Frame state (what the overlay renders)
// ---------------------------------------------------------------------------------------------

export interface FrameLeader {
  from: Pt;
  to: Pt;
  progress: number;
}

export interface FrameLabel {
  text: string;
  at: Pt;
  side: Side;
  opacity: number;
}

export interface FrameCalloutLine {
  key: string;
  code: string;
  reveal: number;
  linked: boolean;
}

export interface FrameCalloutSection {
  chrome: CalloutSection["chrome"];
  label: string;
  file?: string;
  accent?: string;
  reveal: number;
  lines: FrameCalloutLine[];
}

export interface FrameCallout {
  id: string;
  opacity: number;
  x: number;
  y: number;
  width: number;
  kicker?: string;
  title?: string;
  headReveal: number;
  sections: FrameCalloutSection[];
  leaders: FrameLeader[];
  labels: FrameLabel[];
}

export interface FrameFlow {
  from: Pt;
  to: Pt;
  /** Quadratic bezier control point. */
  control: Pt;
  /** Draw-on progress 0→1. */
  progress: number;
  /** Seconds since the flow started (drives the packets). */
  age: number;
  label?: string;
  color: string;
  opacity: number;
  packets: number;
}

export interface FrameRailStep {
  id: string;
  label: string;
  /** 0 = idle, 1 = active (crossfades between keys). */
  active: number;
}

export interface MotionFrame {
  t: number;
  canvas: Rect | null;
  captionStyle: MotionSpec["captionStyle"];
  /** Bottom-centre point subtitles sit on. */
  subtitleAnchor: Pt | null;
  caption: { kicker?: string; text: string; opacity: number; age: number } | null;
  callouts: FrameCallout[];
  pointer: { x: number; y: number; opacity: number; pressed: boolean } | null;
  ripples: { x: number; y: number; age: number; strong: boolean }[];
  focusRings: { rect: Rect; opacity: number }[];
  links: { leader: FrameLeader; opacity: number; color: string }[];
  /** Dim layer opacity and the lit holes cut into it. */
  spotlight: { opacity: number; holes: { rect: Rect; alpha: number }[] } | null;
  flows: FrameFlow[];
  /** Stage rail, centred on `x` with its top at `y`. */
  rail: { x: number; y: number; opacity: number; steps: FrameRailStep[] } | null;
  /** The chapter card on screen: seconds since it started and until it ends. */
  chapter: { spec: ChapterCardSpec; age: number; left: number } | null;
  titleCard: { spec: TitleCardSpec; age: number } | null;
}

const EMPTY_FRAME: MotionFrame = {
  t: 0,
  canvas: null,
  captionStyle: "headline",
  subtitleAnchor: null,
  caption: null,
  callouts: [],
  pointer: null,
  ripples: [],
  focusRings: [],
  links: [],
  spotlight: null,
  flows: [],
  rail: null,
  chapter: null,
  titleCard: null,
};

export const FLOW_COLOR = "#db2777";

export class MotionStore {
  private frame: MotionFrame = EMPTY_FRAME;
  private listeners = new Set<() => void>();
  get = () => this.frame;
  set = (next: MotionFrame) => {
    this.frame = next;
    for (const l of this.listeners) l();
  };
  reset = () => this.set(EMPTY_FRAME);
  subscribe = (l: () => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };
}

/** Stable DOM key of a callout line; leader origins are measured from `[data-im-line=key]`. */
export const calloutLineKey = (calloutId: string, sectionIdx: number, lineIdx: number) =>
  `${calloutId}:${sectionIdx}:${lineIdx}`;

// ---------------------------------------------------------------------------------------------
// Global control surface (used by the recorder and for manual scrubbing in devtools)
// ---------------------------------------------------------------------------------------------

export type MotionStatus = "loading" | "ready" | "playing" | "paused" | "done";

export interface MotionControl {
  status: MotionStatus;
  /** Spec id that is playing. */
  id: string;
  /** Spec length in script seconds (what `seek` and `time` use). */
  scriptDuration: number;
  /** Playback multiplier: 1 = as scripted, 0.85 = 15% slower. */
  speed: number;
  /** Wall-clock length of one playthrough at `speed`. */
  duration: number;
  time: () => number;
  play: () => void;
  pause: () => void;
  seek: (t: number) => void;
  /** Authoring probe: a node's footprint in viewport px at the current frame. */
  nodeRect: (nodeId: string) => Rect | null;
  /** Authoring probe: where a target resolves in viewport px at the current frame. */
  resolve: (target: Target) => Pt | null;
  /** Authoring probe: every scene node with its footprint in viewport px (needs `listNodeIds`). */
  nodes: () => { id: string; rect: Rect | null }[];
}

declare global {
  interface Window {
    __isoMotion?: MotionControl;
  }
}

// ---------------------------------------------------------------------------------------------
// Pure text-cue lookup
// ---------------------------------------------------------------------------------------------

function textAt(cues: TextCue[], slot: string, t: number, resolve: (cue: TextCue) => string): string {
  for (const cue of cues) {
    if (cue.slot !== slot || t < cue.start || t >= cue.sendAt) continue;
    const full = resolve(cue);
    if (cue.mode === "paste") return full;
    const p = clamp01((t - cue.start) / Math.max(1e-6, cue.end - cue.start));
    return full.slice(0, Math.round(full.length * p));
  }
  return "";
}

function spotRect(f: SpotTarget, vp: IsoMotionHost["viewport"] extends () => infer V ? V : never, canvas: Rect | null): Rect | null {
  let r: Rect | null = null;
  if (f.kind === "dom") r = elementRect(f.selector);
  else if (vp && canvas) {
    const n = vp.getNodeScreenRect(f.node);
    r = n ? { x: canvas.x + n.x, y: canvas.y + n.y, width: n.width, height: n.height } : null;
  }
  if (!r) return null;
  const pad = f.pad ?? (f.kind === "dom" ? 6 : 16);
  return { x: r.x - pad, y: r.y - pad, width: r.width + pad * 2, height: r.height + pad * 2 };
}

// ---------------------------------------------------------------------------------------------
// The hook
// ---------------------------------------------------------------------------------------------

export interface UseIsoMotionOptions {
  spec: MotionSpec;
  host: IsoMotionHost;
  /** Mount the control surface (`window.__isoMotion`). */
  enabled: boolean;
  /** Host is ready to be driven (engine loaded, events available). */
  ready: boolean;
  /** Start playing ~0.9s after ready; otherwise wait for `__isoMotion.play()`. */
  autoplay: boolean;
  speed?: number;
}

export function useIsoMotion({ spec, host, enabled, ready, autoplay, speed = 1 }: UseIsoMotionOptions) {
  const storeRef = useRef<MotionStore | null>(null);
  if (!storeRef.current) storeRef.current = new MotionStore();
  const hostRef = useRef(host);
  hostRef.current = host;

  useEffect(() => {
    if (!enabled) return;
    const store = storeRef.current!;
    const noop = () => undefined;
    const control: MotionControl = {
      status: "loading",
      id: spec.id,
      scriptDuration: spec.duration,
      speed,
      duration: spec.duration / speed,
      time: () => 0,
      play: noop,
      pause: noop,
      seek: noop,
      nodeRect: (nodeId) => {
        const h = hostRef.current;
        const canvas = toRect(h.canvas()?.getBoundingClientRect());
        const r = h.viewport()?.getNodeScreenRect(nodeId);
        return r && canvas ? { x: canvas.x + r.x, y: canvas.y + r.y, width: r.width, height: r.height } : null;
      },
      resolve: (target) => {
        const h = hostRef.current;
        return resolveTarget(target, h.viewport(), toRect(h.canvas()?.getBoundingClientRect()));
      },
      nodes: () => (hostRef.current.viewport()?.listNodeIds?.() ?? []).map((id) => ({ id, rect: control.nodeRect(id) })),
    };
    window.__isoMotion = control;
    return () => {
      if (window.__isoMotion === control) delete window.__isoMotion;
      store.reset();
    };
  }, [enabled, speed, spec]);

  useEffect(() => {
    if (!enabled || !ready) return;
    const store = storeRef.current!;
    const duration = spec.duration;
    const textCues = spec.text ?? [];
    const textSlots = [...new Set(textCues.map((c) => c.slot))];
    const clicks = spec.pointer?.clicks ?? [];
    const holds = spec.pointer?.holds ?? [];
    let raf = 0;
    let playing = false;
    let startedAt = 0;
    let currentT = 0;
    let lastFrameT: number | null = null;
    let lastCursor = -1;
    const lastText = new Map<string, string>();
    const toggleState = new Map<number, boolean>();

    const cueText = (cue: TextCue) =>
      typeof cue.text === "string" ? cue.text : hostRef.current.eventText?.(cue.text.event) ?? "";

    const applyFrame = (t: number, continuous: boolean) => {
      const h = hostRef.current;
      const vp = h.viewport();
      const dt = continuous && lastFrameT !== null ? Math.max(0, t - lastFrameT) : 1;
      lastFrameT = t;

      // 1) Recorded events
      if (spec.events && h.seek) {
        const max = h.eventCount?.() ?? Infinity;
        const cursor = Math.max(0, Math.min(max, sampleIntKeys(spec.events.keys, t, spec.events.easeAbove)));
        if (cursor !== lastCursor) {
          lastCursor = cursor;
          h.seek(cursor);
        }
      }

      // 2) Typed text
      for (const slot of textSlots) {
        const text = textAt(textCues, slot, t, cueText);
        if (text !== lastText.get(slot)) {
          lastText.set(slot, text);
          h.setText?.(slot, text);
        }
      }

      // 3) Host toggles
      (spec.toggles ?? []).forEach((cue, i) => {
        const on = t >= cue.start && t < cue.end;
        if ((toggleState.get(i) ?? false) !== on) {
          toggleState.set(i, on);
          h.toggle?.(cue.action, on, cue.args);
        }
      });

      // 4) Camera
      const canvas = toRect(h.canvas()?.getBoundingClientRect());
      if (vp && canvas) {
        const cam = cameraAt(spec.camera, vp, canvas, t);
        if (cam) vp.setCamera(cam);
      }

      // 5) DOM fades on the motion clock
      for (const cue of spec.domFades ?? []) {
        const el = document.querySelector<HTMLElement>(cue.selector);
        if (!el) continue;
        const o = easeOutCubic(
          Math.min(clamp01((t - cue.start) / (cue.fadeIn ?? 0.28)), clamp01((cue.end - t) / (cue.fadeOut ?? 0.25)))
        );
        el.style.opacity = String(o);
        if (cue.slideX || cue.scaleFrom) {
          const scale = cue.scaleFrom ? cue.scaleFrom + (1 - cue.scaleFrom) * o : 1;
          el.style.transform = `translateX(${(1 - o) * (cue.slideX ?? 0)}px) scale(${scale})`;
        }
      }

      // 6) App choreography
      h.onFrame?.({ t, dt, continuous });

      // 7) Overlay frame
      const caption = (() => {
        for (const c of spec.captions ?? []) {
          const o = windowOpacity(t, c.start, c.end, 0.3, 0.25);
          if (o > 0) return { kicker: c.kicker, text: c.text, opacity: o, age: t - c.start };
        }
        return null;
      })();

      const floor = toRect(h.subtitleFloor?.()?.getBoundingClientRect());
      const subtitleAnchor: Pt | null = canvas
        ? {
            x: canvas.x + canvas.width / 2,
            y: Math.min(canvas.y + canvas.height, floor ? floor.y : Infinity) - 20,
          }
        : null;

      const callouts: FrameCallout[] = [];
      if (canvas) {
        for (const cue of spec.callouts ?? []) {
          const opacity = windowOpacity(t, cue.start, cue.end, 0.32, 0.28);
          if (opacity <= 0) continue;
          const local = t - cue.start;
          const hasHead = Boolean(cue.kicker || cue.title);
          const linesStart = hasHead ? 0.28 : 0.12;
          const leaders: FrameLeader[] = [];
          const labels: FrameLabel[] = [];
          let lineOrder = 0;
          let linkIdx = 0;
          const sections = cue.sections.map((sec, si): FrameCalloutSection => {
            const reveal = easeOutCubic(clamp01((local - linesStart - lineOrder * 0.05 + 0.08) / 0.3));
            const lines = sec.lines.map((line, li): FrameCalloutLine => {
              const lineReveal = easeOutCubic(clamp01((local - linesStart - lineOrder * 0.05) / 0.28));
              lineOrder++;
              const key = calloutLineKey(cue.id, si, li);
              if (line.link) {
                const to = resolveTarget(line.link.to, vp, canvas);
                // Leader origin: the rendered line's row at the callout's right edge (last frame's DOM).
                const lineEl = document.querySelector(`[data-im-line="${key}"]`);
                const lr = lineEl?.getBoundingClientRect();
                const cr = lineEl?.closest(".im-callout")?.getBoundingClientRect();
                if (to && lr && cr) {
                  const leaderStart = linesStart + 0.35 + linkIdx * 0.22;
                  const fromX = to.x >= cr.left + cr.width / 2 ? cr.right : cr.left;
                  leaders.push({
                    from: { x: fromX, y: lr.top + lr.height / 2 },
                    to,
                    progress: easeInOutCubic(clamp01((local - leaderStart) / 0.5)),
                  });
                  if (line.link.label) {
                    labels.push({
                      text: line.link.label,
                      at: to,
                      side: line.link.labelSide ?? "right",
                      opacity: easeOutCubic(clamp01((local - leaderStart - 0.42) / 0.3)),
                    });
                  }
                }
                linkIdx++;
              }
              return { key, code: line.code, reveal: lineReveal, linked: Boolean(line.link) };
            });
            return { chrome: sec.chrome, label: sec.label, file: sec.file, accent: sec.accent, reveal, lines };
          });
          callouts.push({
            id: cue.id,
            opacity,
            x: canvas.x + cue.x,
            y: canvas.y + cue.y,
            width: cue.width,
            kicker: cue.kicker,
            title: cue.title,
            headReveal: easeOutCubic(clamp01((local - 0.05) / 0.35)),
            sections,
            leaders,
            labels,
          });
        }
      }

      // Pointer
      let pointer: MotionFrame["pointer"] = null;
      const keys = spec.pointer?.keys ?? [];
      for (let i = 0; i < keys.length - 1; i++) {
        const a = keys[i];
        const b = keys[i + 1];
        if (t < a.t || t > b.t) continue;
        const pa = resolveTarget(a.at, vp, canvas);
        const pb = resolveTarget(b.at, vp, canvas);
        if (pa && pb) {
          const p = easeInOutCubic(clamp01((t - a.t) / Math.max(1e-6, b.t - a.t)));
          const opacity = lerp(a.opacity, b.opacity, p);
          if (opacity > 0.01) {
            const pressed =
              clicks.some((c) => t >= c && t < c + 0.14) || holds.some((hd) => t >= hd.start && t <= hd.end);
            pointer = { x: lerp(pa.x, pb.x, p), y: lerp(pa.y, pb.y, p), opacity, pressed };
          }
        }
        break;
      }

      const ripples: MotionFrame["ripples"] = [];
      for (const c of [...clicks, ...holds.map((hd) => hd.start)]) {
        const age = (t - c) / 0.55;
        if (age >= 0 && age <= 1 && pointer) ripples.push({ x: pointer.x, y: pointer.y, age, strong: true });
      }
      for (const cue of textCues) {
        if (!cue.submit || clicks.some((c) => Math.abs(c - cue.sendAt) < 0.2)) continue;
        const age = (t - cue.sendAt) / 0.5;
        if (age < 0 || age > 1) continue;
        const at = resolveTarget(cue.submit, vp, canvas);
        if (at) ripples.push({ ...at, age, strong: false });
      }

      const links: MotionFrame["links"] = [];
      for (const cue of spec.links ?? []) {
        const opacity = windowOpacity(t, cue.start, cue.end, 0.28, 0.25);
        if (opacity <= 0) continue;
        const from = resolveTarget(cue.from, vp, canvas);
        const to = resolveTarget(cue.to, vp, canvas);
        if (!from || !to) continue;
        links.push({
          leader: { from, to, progress: easeInOutCubic(clamp01((t - cue.start - 0.12) / 0.4)) },
          opacity,
          color: cue.color ?? "#16a34a",
        });
      }

      const focusRings: MotionFrame["focusRings"] = [];
      for (const cue of spec.focusRings ?? []) {
        const opacity = windowOpacity(t, cue.start, cue.end, 0.35, 0.35);
        const rect = opacity > 0 ? elementRect(cue.selector) : null;
        if (rect) focusRings.push({ rect, opacity });
      }

      // Spotlight: crossfade lit holes between keys; the dim itself follows the track window.
      let spotlight: MotionFrame["spotlight"] = null;
      const sp = spec.spotlight;
      if (sp) {
        const win = windowOpacity(t, sp.start, sp.end, 0.4, 0.4);
        const k = keyIndexAt(sp.keys, t);
        if (win > 0 && k >= 0) {
          const cur = sp.keys[k];
          const prev = k > 0 ? sp.keys[k - 1] : null;
          const mix = prev ? easeInOutCubic(clamp01((t - cur.at) / 0.4)) : 1;
          const dimOf = (key: (typeof sp.keys)[number]) => key.dim ?? sp.dim ?? 0.4;
          const dim = prev ? lerp(dimOf(prev), dimOf(cur), mix) : dimOf(cur);
          const alphaById = new Map<string, { focus: SpotTarget; alpha: number }>();
          const add = (focus: SpotTarget[], alpha: number) => {
            for (const f of focus) {
              const id = JSON.stringify(f);
              const prior = alphaById.get(id)?.alpha ?? 0;
              alphaById.set(id, { focus: f, alpha: Math.min(1, prior + alpha) });
            }
          };
          add(cur.focus, mix);
          if (prev) add(prev.focus, 1 - mix);
          const holes: { rect: Rect; alpha: number }[] = [];
          for (const { focus, alpha } of alphaById.values()) {
            if (alpha < 0.01) continue;
            const rect = spotRect(focus, vp, canvas);
            if (rect) holes.push({ rect, alpha });
          }
          spotlight = { opacity: win * dim, holes };
        }
      }

      // Flows: quadratic arrows bowed sideways, drawn on, with packets travelling along them.
      const flows: FrameFlow[] = [];
      for (const cue of spec.flows ?? []) {
        const opacity = windowOpacity(t, cue.start, cue.end, 0.25, 0.3);
        if (opacity <= 0) continue;
        const from = resolveTarget(cue.from, vp, canvas);
        const to = resolveTarget(cue.to, vp, canvas);
        if (!from || !to) continue;
        const bend = cue.bend ?? 0.18;
        const control = {
          x: (from.x + to.x) / 2 - (to.y - from.y) * bend,
          y: (from.y + to.y) / 2 + (to.x - from.x) * bend,
        };
        flows.push({
          from,
          to,
          control,
          progress: easeInOutCubic(clamp01((t - cue.start) / 0.55)),
          age: t - cue.start,
          label: cue.label,
          color: cue.color ?? FLOW_COLOR,
          opacity,
          packets: cue.packets ?? 2,
        });
      }

      // Stage rail
      let rail: MotionFrame["rail"] = null;
      const rs = spec.stageRail;
      if (rs && canvas) {
        const opacity = windowOpacity(t, rs.start, rs.end, 0.4, 0.3);
        if (opacity > 0) {
          const k = keyIndexAt(rs.keys, t);
          const cur = k >= 0 ? rs.keys[k] : null;
          const prev = k > 0 ? rs.keys[k - 1] : null;
          const mix = cur ? easeOutCubic(clamp01((t - cur.at) / 0.35)) : 0;
          rail = {
            x: canvas.x + canvas.width / 2,
            y: canvas.y + 14,
            opacity,
            steps: rs.steps.map((step) => ({
              id: step.id,
              label: step.label,
              active: Math.min(
                1,
                (cur?.active.includes(step.id) ? mix : 0) + (prev?.active.includes(step.id) ? 1 - mix : 0)
              ),
            })),
          };
        }
      }

      const ch = spec.chapters?.find((c) => t >= c.start && t <= c.end);
      const chapter: MotionFrame["chapter"] = ch ? { spec: ch, age: t - ch.start, left: ch.end - t } : null;

      store.set({
        t,
        canvas,
        captionStyle: spec.captionStyle,
        subtitleAnchor,
        caption,
        callouts,
        pointer,
        ripples,
        focusRings,
        links,
        spotlight,
        flows,
        rail,
        chapter,
        titleCard:
          spec.titleCard && t >= spec.titleCard.start
            ? { spec: spec.titleCard, age: t - spec.titleCard.start }
            : null,
      });
    };

    const control = window.__isoMotion;

    const tick = (now: number) => {
      raf = 0;
      if (!playing) return;
      currentT = Math.min(duration, ((now - startedAt) / 1000) * speed);
      applyFrame(currentT, true);
      if (currentT >= duration) {
        playing = false;
        if (control) control.status = "done";
        return;
      }
      raf = window.requestAnimationFrame(tick);
    };

    const play = () => {
      playing = true;
      startedAt = performance.now() - (currentT * 1000) / speed;
      if (control) control.status = "playing";
      if (!raf) raf = window.requestAnimationFrame(tick);
    };
    const pause = () => {
      playing = false;
      if (control) control.status = "paused";
    };
    const seek = (t: number) => {
      pause();
      currentT = Math.max(0, Math.min(duration, t));
      lastFrameT = null;
      applyFrame(currentT, false);
    };

    if (control) {
      control.time = () => currentT;
      control.play = () => {
        if (currentT >= duration) seek(0);
        play();
      };
      control.pause = pause;
      control.seek = seek;
    }

    // Settle the first frame so the page is camera-ready before playback starts.
    seek(0);
    if (control) control.status = "ready";
    const autoplayTimer = autoplay ? window.setTimeout(play, 900) : null;

    return () => {
      if (autoplayTimer !== null) window.clearTimeout(autoplayTimer);
      if (raf) window.cancelAnimationFrame(raf);
      playing = false;
    };
  }, [enabled, ready, autoplay, speed, spec]);

  return storeRef.current;
}
