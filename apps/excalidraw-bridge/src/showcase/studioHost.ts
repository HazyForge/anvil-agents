// Adapts the Iso Studio app to the iso-motion library: recorded events, the chat composer, the
// visual-diff modal, and the chat drawer's entrance animation. Everything studio-specific that
// a storyboard needs lives here, not in the library.

import {
  clamp01,
  easeOutCubic,
  sampleIntKeys,
  type IsoMotionHost,
  type IsoMotionViewport,
  type MotionSpec,
} from "../iso-motion";
import type { ShowcaseConveyorState } from "../conveyorRender";
import type { IsoViewportHandle } from "../IsoViewport";
import type { VizEvent } from "../types";
import type { StoryboardConveyorTiming } from "./storyboards/types";
import { COMPOSER } from "./studioTargets";

/** `toggles` action that opens the visual diff of `{ projectId, path }`. */
export const DIFF_ACTION = "diff";

export interface StudioHostDeps {
  viewport: () => (IsoMotionViewport & Pick<IsoViewportHandle, "setShowcaseConveyor">) | null;
  spec: MotionSpec;
  conveyorTiming?: StoryboardConveyorTiming;
  events: () => VizEvent[];
  eventCount: () => number;
  eventText: (index: number) => string;
  seek: (cursor: number) => void;
  setComposer: (text: string) => void;
  openDiff: (projectId: string, path: string) => void;
  closeDiff: () => void;
}

/**
 * Pure deterministic first script time `t` when `sampleIntKeys(keys, t)` first reaches `>= targetCursor`.
 * Guarantees scrubbing, rewinding, and virtual-clock capture compute identical parcel trajectories.
 */
function firstScriptTimeForCursor(
  keys: [number, number][],
  targetCursor: number,
  easeAbove = 100
): number | null {
  if (keys.length === 0) return null;
  if (keys[0][1] >= targetCursor) return keys[0][0];
  for (let i = 1; i < keys.length; i++) {
    const [t0, v0] = keys[i - 1];
    const [t1, v1] = keys[i];
    if (v1 >= targetCursor && v0 < targetCursor) {
      let lo = t0;
      let hi = t1;
      for (let iter = 0; iter < 18; iter++) {
        const mid = (lo + hi) * 0.5;
        if (sampleIntKeys(keys, mid, easeAbove) >= targetCursor) hi = mid;
        else lo = mid;
      }
      return hi;
    }
  }
  return null;
}

export function createStudioHost(deps: StudioHostDeps): IsoMotionHost {
  const rowSeenAt = new WeakMap<Element, number>();
  let cachedEventsRef: VizEvent[] | null = null;
  let cachedLaunchMap: Record<string, number> = {};
  let cachedConsumeMap: Record<string, number> = {};

  const timing: StoryboardConveyorTiming = deps.conveyorTiming ?? {
    beltCellsPerSec: 12.0,
    dockHoldSec: 0.35,
    entrySec: 0.5,
    burstStaggerSec: 0.32,
  };

  const getParcelSchedule = (): {
    launch: Record<string, number>;
    consume: Record<string, number>;
  } => {
    const evs = deps.events();
    if (evs === cachedEventsRef) {
      return { launch: cachedLaunchMap, consume: cachedConsumeMap };
    }
    cachedEventsRef = evs;
    const keys = deps.spec.events?.keys ?? [];
    const easeAbove = deps.spec.events?.easeAbove ?? 100;
    const launchOut: Record<string, number> = {};
    const consumeOut: Record<string, number> = {};
    const lastByBurst = new Map<string, number>();
    const burstSeqById = new Map<string, number>();

    for (let i = 0; i < evs.length; i++) {
      const ev = evs[i];
      if (ev.type === "burst_flushed") {
        const burstId = typeof ev.burst_id === "string" ? ev.burst_id : "";
        const burstSeq = typeof ev.burst_seq === "number" ? ev.burst_seq : 0;
        if (burstId) burstSeqById.set(burstId, burstSeq);
        const firstT = firstScriptTimeForCursor(keys, i + 1, easeAbove);
        if (firstT !== null) {
          launchOut[`burst_parcel_${burstSeq}`] = firstT;
        }
        continue;
      }
      if (ev.type === "burst_categorized") {
        const burstId = typeof ev.burst_id === "string" ? ev.burst_id : "";
        const burstSeq = burstSeqById.get(burstId);
        const firstT = firstScriptTimeForCursor(keys, i + 1, easeAbove);
        if (burstSeq !== undefined && firstT !== null) {
          consumeOut[`burst_parcel_${burstSeq}`] = firstT;
        }
        continue;
      }
      if (ev.type === "outbound_delivered") {
        const batchId = typeof ev.batch_id === "string" ? ev.batch_id : "";
        const firstT = firstScriptTimeForCursor(keys, i + 1, easeAbove);
        if (batchId && firstT !== null) {
          launchOut[`outbound_parcel_${batchId}`] = firstT;
        }
        continue;
      }
      if (ev.type !== "clause_routed") continue;
      const burstId = typeof ev.burst_id === "string" ? ev.burst_id : "";
      const clauseIndex = typeof ev.clause_index === "number" ? ev.clause_index : 0;
      const firstT = firstScriptTimeForCursor(keys, i + 1, easeAbove);
      if (firstT === null) continue;
      const prevT = lastByBurst.get(burstId);
      const launchT =
        prevT !== undefined ? Math.max(firstT, prevT + timing.burstStaggerSec) : firstT;
      lastByBurst.set(burstId, launchT);
      launchOut[`parcel_${burstId}_${clauseIndex}`] = launchT;
    }
    cachedLaunchMap = launchOut;
    cachedConsumeMap = consumeOut;
    return { launch: launchOut, consume: consumeOut };
  };

  return {
    viewport: deps.viewport,
    canvas: () => document.querySelector(".canvas-pane"),
    subtitleFloor: () => document.querySelector(".timeline-dock"),
    eventCount: deps.eventCount,
    eventText: deps.eventText,
    seek: deps.seek,

    setText: (slot, text) => {
      if (slot !== COMPOSER) return;
      deps.setComposer(text);
      const input = document.querySelector<HTMLInputElement>(".chat-composer input");
      if (!input) return;
      if (text) {
        if (document.activeElement !== input) input.focus({ preventScroll: true });
      } else if (document.activeElement === input) {
        input.blur();
      }
      // Keep the caret end in view while long messages type in.
      window.requestAnimationFrame(() => {
        input.scrollLeft = input.scrollWidth;
      });
    },

    toggle: (action, on, args) => {
      if (action !== DIFF_ACTION) return;
      const a = args as { projectId: string; path: string };
      if (on) deps.openDiff(a.projectId, a.path);
      else deps.closeDiff();
    },

    // Drive pure Showcase conveyor clock + chat drawer eased scroll & bubble entrances.
    onFrame: ({ t, dt, continuous }) => {
      const vp = deps.viewport();
      if (vp) {
        const sched = getParcelSchedule();
        const state: ShowcaseConveyorState = {
          t,
          parcelLaunchSec: sched.launch,
          parcelConsumeSec: sched.consume,
          beltCellsPerSec: timing.beltCellsPerSec,
          dockHoldSec: timing.dockHoldSec,
          entrySec: timing.entrySec,
        };
        vp.setShowcaseConveyor(state);
      }

      const chatEl = document.querySelector<HTMLElement>(".chat-messages");
      if (!chatEl) return;
      const target = chatEl.scrollHeight - chatEl.clientHeight;
      const k = continuous ? 1 - Math.exp(-dt * 7) : 1;
      chatEl.scrollTop = chatEl.scrollTop + (target - chatEl.scrollTop) * k;
      chatEl.querySelectorAll<HTMLElement>(".chat-row").forEach((row) => {
        let seen = rowSeenAt.get(row);
        if (seen === undefined) {
          seen = continuous ? t : -100;
          rowSeenAt.set(row, seen);
        }
        const age = t - seen;
        const p = easeOutCubic(clamp01(age / 0.42));
        row.style.opacity = String(p);
        row.style.transform = p >= 1 ? "" : `translateY(${(1 - p) * 14}px)`;
        const bubble = row.querySelector<HTMLElement>(".chat-bubble");
        if (bubble) {
          const glow = 1 - clamp01(age / 1.6);
          bubble.style.boxShadow =
            glow > 0.01
              ? `0 0 0 ${(3.5 * glow).toFixed(2)}px rgba(37, 99, 235, ${(0.28 * glow).toFixed(3)})`
              : "";
        }
      });
    },
  };
}
